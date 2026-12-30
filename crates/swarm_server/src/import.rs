//! Turns the agents on duty in Mycelium into agents of Swarm.

use runtime_protocol::id::{ChatId, GroupId, MachineId};
use serde::Deserialize;
use swarm_protocol::{
    action::Start,
    agent::{Duty, Place},
    book::Book,
    id::AgentId,
    import::{Found, LeftOut, Part, State},
    timer::{SHORTEST_MINUTES, Timer},
};

const LONGEST_NAME: usize = 80;
const LONGEST_MINUTES: u32 = 24 * 60;
/// Mycelium does not say which branch is the default one.
const DEFAULT_BRANCH: &str = "main";

/// The part of Mycelium's setup export that is about its agents.
#[derive(Clone, Debug, Deserialize)]
pub struct Mycelium {
    pub groups: Vec<ListedGroup>,
    pub machines: Vec<Machine>,
    pub duties: Vec<Known>,
    pub projects: Vec<Project>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ListedGroup {
    pub id: GroupId,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Machine {
    pub id: String,
    pub name: String,
    /// The machine here that it is.
    pub runtime_machine: Option<MachineId>,
}

/// A duty with the assistant or chat that has it.
#[derive(Clone, Debug, Deserialize)]
pub struct Known {
    pub holder: Holder,
    pub text: String,
    pub role: Option<Role>,
    pub paused: bool,
    pub overseer: bool,
    pub wake_every_seconds: u32,
    pub wake_on: Vec<String>,
    pub five_hour_limit: f64,
    pub weekly_limit: f64,
    pub daily_token_cap: i64,
    pub project_ids: Vec<String>,
    pub branch_prefix: String,
    pub comment_write_up: bool,
    pub post_digest: bool,
    pub docker: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Holder {
    pub id: AgentId,
    pub name: String,
    pub group_id: Option<GroupId>,
    pub folder: Option<String>,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Role {
    pub text: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub checkouts: Vec<Checkout>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Checkout {
    pub machine_id: String,
    pub path: String,
}

impl Mycelium {
    /// Every agent with a duty, in the order Mycelium lists them.
    pub fn found(&self, here: &Book) -> Vec<Found> {
        let duties = self.duties.iter();
        duties.map(|known| self.convert(known, here)).collect()
    }

    fn convert(&self, known: &Known, here: &Book) -> Found {
        let mut left_out = Vec::new();
        let name = short_name(&known.holder.name, &mut left_out);
        let group = self.group(known.holder.group_id, &mut left_out);
        let timer = timer(known.wake_every_seconds, &mut left_out);
        let works_on = self.folders(known, &mut left_out);
        let pushed = pushed(known, &works_on, &mut left_out);
        no_place_here(known, &mut left_out);
        let role = known.role.as_ref();
        let start = Start {
            agent: known.holder.id,
            chat: ChatId::generate(),
            name,
            group,
            duty: Duty {
                text: known.text.trim().to_owned(),
                timer: Some(timer),
                pushed,
                works_on,
                may_start: 0,
                route: None,
                tokens_a_day: u64::try_from(known.daily_token_cap).unwrap_or(0).max(1),
            },
            instructions: role.map_or(String::new(), |role| role.text.trim().to_owned()),
        };
        let state = state(&start, here);
        Found {
            start,
            state,
            runs_there: !known.paused,
            left_out,
        }
    }

    fn group(&self, wanted: Option<GroupId>, left_out: &mut Vec<LeftOut>) -> Option<GroupId> {
        let wanted = wanted?;
        let is_there = self.groups.iter().any(|group| group.id == wanted);
        if !is_there {
            leave_out(left_out, "Its group", "It is no longer in Mycelium.");
        }

        is_there.then_some(wanted)
    }

    fn folders(&self, known: &Known, left_out: &mut Vec<LeftOut>) -> Vec<Place> {
        let mut places = Vec::new();
        for wanted in &known.project_ids {
            let Some(project) = self.projects.iter().find(|project| project.id == *wanted) else {
                let reason = "It is no longer in Mycelium.";
                leave_out(left_out, "One of its projects", reason);
                continue;
            };

            for checkout in &project.checkouts {
                let mut machines = self.machines.iter();
                let machine = machines.find(|machine| machine.id == checkout.machine_id);
                let here = machine.and_then(|machine| machine.runtime_machine.clone());
                if let Some(machine) = here {
                    places.push(Place {
                        machine,
                        folder: Some(checkout.path.clone()),
                    });
                } else {
                    let on = machine.map_or("another machine", |machine| machine.name.as_str());
                    let what = format!("The folder of {} on {on}", project.name);
                    leave_out(left_out, what, "No machine here has this name.");
                }
            }
        }

        let own = known.holder.folder.as_deref();
        let own = own.filter(|own| !own.is_empty());
        let is_known = |own: &str| {
            let mut places = places.iter();
            places.any(|place| place.folder.as_deref() == Some(own))
        };
        if let Some(own) = own.filter(|own| !is_known(own)) {
            let what = format!("The folder {own} of its chat");
            leave_out(left_out, what, "Only folders of its projects come over.");
        }

        places
    }
}

fn leave_out(left_out: &mut Vec<LeftOut>, what: impl Into<String>, reason: impl Into<String>) {
    left_out.push(LeftOut {
        what: what.into(),
        reason: reason.into(),
    });
}

/// A chat with a duty has its title as its name, which can be longer.
fn short_name(name: &str, left_out: &mut Vec<LeftOut>) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let name = words.join(" ");
    if name.chars().count() <= LONGEST_NAME {
        return name;
    }

    let reason = format!("A name has at most {LONGEST_NAME} characters.");
    leave_out(left_out, "The end of its name", reason);
    let kept: String = name.chars().take(LONGEST_NAME - 1).collect();
    format!("{}…", kept.trim_end())
}

fn timer(seconds: u32, left_out: &mut Vec<LeftOut>) -> Timer {
    let wanted = seconds.div_ceil(60);
    let minutes = wanted.clamp(SHORTEST_MINUTES, LONGEST_MINUTES);
    if minutes != wanted {
        let what = format!("Its timer of {wanted} minutes");
        let reason = format!(
            "It is {minutes} minutes here. A timer has {SHORTEST_MINUTES} to {LONGEST_MINUTES}."
        );
        leave_out(left_out, what, reason);
    }

    Timer::Every { minutes }
}

fn pushed(known: &Known, works_on: &[Place], left_out: &mut Vec<LeftOut>) -> Option<String> {
    let waits_for = known.wake_on.iter().any(|event| event == "push");
    if !waits_for {
        return None;
    }

    if works_on.is_empty() {
        let reason = "None of its folders is on a machine here.";
        leave_out(left_out, "Rounds after a push", reason);
        return None;
    }

    if known.project_ids.len() > 1 {
        let reason = "Only the repository in the first folder is watched.";
        leave_out(
            left_out,
            "Rounds after a push to its other projects",
            reason,
        );
    }

    let reason = format!("Change the branch in its duty if it is not {DEFAULT_BRANCH}.");
    leave_out(left_out, "The name of the default branch", reason);
    Some(DEFAULT_BRANCH.to_owned())
}

/// What Swarm has nothing for.
fn no_place_here(known: &Known, left_out: &mut Vec<LeftOut>) {
    for event in &known.wake_on {
        let what = match event.as_str() {
            "push" => continue,
            "issue" => "Rounds after a new issue or a comment".to_owned(),
            "ci_failure" => "Rounds after a failed CI run".to_owned(),
            "dependency_release" => "Rounds after a release of a dependency".to_owned(),
            other => format!("Rounds after the event {other}"),
        };
        leave_out(left_out, what, "Here only a push can start a round.");
    }

    let windows = format!(
        "Its limits of {}% of the 5-hour window and {}% of the weekly one",
        known.five_hour_limit, known.weekly_limit
    );
    leave_out(
        left_out,
        windows,
        "Here an agent has a limit of tokens a day.",
    );
    if let Some(model) = &known.holder.model {
        let what = format!("Its model {model}");
        leave_out(left_out, what, "It uses the route of its group here.");
    }

    if known.docker {
        let reason = "The policy of its group decides this here.";
        leave_out(left_out, "The approval for Docker", reason);
    }

    if known.overseer {
        let reason = "Every agent here has the same rights.";
        leave_out(left_out, "What it may do as the Overseer", reason);
    }

    if known.comment_write_up || known.post_digest {
        let reason = "Swarm has no issues and no feed.";
        leave_out(left_out, "Its write-ups on issues and its digests", reason);
    }

    if !known.branch_prefix.is_empty() {
        let what = format!("The start {} of the branches it makes", known.branch_prefix);
        let reason = "Name it in its duty if the agent should keep it.";
        leave_out(left_out, what, reason);
    }

    leave_out(
        left_out,
        "Its rounds and results so far",
        "They stay in Mycelium.",
    );
}

fn state(start: &Start, book: &Book) -> State {
    let Some(kept) = book.agents.get(&start.agent) else {
        return match book.gone.contains_key(&start.agent) {
            true => State::Deleted,
            false => State::New,
        };
    };

    let (here, there) = (&kept.value.duty, &start.duty);
    let instructions = book.instructions(start.agent);
    let parts = [
        (Part::Name, kept.value.name != start.name),
        (Part::Group, kept.group() != start.group),
        (Part::Duty, here.text != there.text),
        (Part::Instructions, instructions != start.instructions),
        (Part::Timer, here.timer != there.timer),
        (Part::Pushed, here.pushed != there.pushed),
        (Part::Folders, here.works_on != there.works_on),
        (Part::TokenLimit, here.tokens_a_day != there.tokens_a_day),
    ];
    let differs = parts.into_iter().filter(|(_, is_other)| *is_other);
    State::Here {
        differs: differs.map(|(part, _)| part).collect(),
    }
}

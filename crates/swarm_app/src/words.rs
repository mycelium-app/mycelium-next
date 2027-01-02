//! What the window says about agents, their duties and their rounds. All times
//! are UTC.

use jiff::{Timestamp as Moment, ZonedDateTime, tz::TimeZone};
use runtime_protocol::{
    command::MachineSummary,
    id::{MachineId, Timestamp},
    log,
};
use swarm_protocol::{
    agent::{Agent, Duty, Place, Wake},
    book::Book,
    id::AgentId,
    time::{DAY, HOUR, MINUTE, day},
    timer::Timer,
};

const THOUSAND: u64 = 1000;
const MILLION: u64 = 1_000_000;

/// What the icon behind the name of an agent says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    NeedsYou,
    Working,
    Still,
    Paused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub mark: Mark,
    pub text: String,
}

/// `chat` is how the agent's chat is, if it has one yet, and `doing` what it does
/// in the turn it is in. `machines` are all there are, or none if they are not known
/// yet.
pub fn state(
    book: &Book,
    id: AgentId,
    agent: &Agent,
    chat: Option<log::Status>,
    doing: Option<&str>,
    machines: &[MachineSummary],
    now: Timestamp,
) -> State {
    let offline = waits_for_machine(agent, machines);
    let is_on = book.group_of(id).is_none_or(|group| book.choices(group).on);
    let rests_until = book.rests_until(id, now);
    let (mark, text) = match (chat, rests_until) {
        (Some(log::Status::Waiting), _) => (Mark::NeedsYou, "Needs you".to_owned()),
        _ if agent.stopping => (Mark::Working, "Stopping".to_owned()),
        _ if agent.is_archived() => (Mark::Still, archived(agent, now)),
        (Some(log::Status::Working | log::Status::Starting), _) => {
            (Mark::Working, doing.unwrap_or("Working").to_owned())
        }
        _ if agent.claim.is_some() => offline.map_or_else(
            || (Mark::Working, "Starting a round".to_owned()),
            |offline| (Mark::Still, offline),
        ),
        _ if agent.paused => (Mark::Paused, "Paused".to_owned()),
        _ if !is_on => (Mark::Paused, "Off for its group".to_owned()),
        _ if !agent.may_use_more(now) || !book.may_use_more(now) => {
            (Mark::Paused, "No tokens left until 00:00 UTC".to_owned())
        }
        (_, Some(until)) if !agent.waiting.iter().any(Wake::is_asked_for) => {
            (Mark::Still, format!("Rests until {} UTC", clock(until)))
        }
        _ if offline.is_some() => (Mark::Still, offline.unwrap_or_default()),
        _ if !agent.waiting.is_empty() => (Mark::Working, "Starting a round".to_owned()),
        _ => (Mark::Still, waits_for(agent, now)),
    };
    State { mark, text }
}

/// "Archived 5 min ago" or "Archived 12 December".
fn archived(agent: &Agent, now: Timestamp) -> String {
    let at = agent.archived.as_ref().map_or(now, |archived| archived.at);
    if now.0.saturating_sub(at.0) < DAY {
        format!("Archived {}", ago(at, now))
    } else {
        format!("Archived {}", utc(at).strftime("%-d %B"))
    }
}

/// `None` if its next round can start on a machine that is online.
fn waits_for_machine(agent: &Agent, machines: &[MachineSummary]) -> Option<String> {
    let needed = agent.next_on();
    let known = |id: &MachineId| machines.iter().find(|machine| machine.machine == *id);
    let is_online = |id: &&MachineId| known(id).is_some_and(|machine| machine.is_online);
    if machines.is_empty() || needed.is_empty() || needed.iter().any(is_online) {
        return None;
    }

    let names: Vec<&str> = needed
        .into_iter()
        .filter_map(|id| Some(known(id)?.name.as_str()))
        .collect();
    Some(match names.as_slice() {
        [] => "Waits for a machine that was removed".to_owned(),
        [name] => format!("Waits for {name}, which is offline"),
        names => format!("Waits for {}, which are offline", names.join(" or ")),
    })
}

fn waits_for(agent: &Agent, now: Timestamp) -> String {
    let woken = agent.wake_ups.iter().map(|wake_up| wake_up.at);
    match agent.next_at.into_iter().chain(woken).min() {
        Some(at) if at.0 < now.0 + DAY => format!("Next at {} UTC", clock(at)),
        Some(at) => format!("Next on {}", utc(at).strftime("%A at %H:%M UTC")),
        None if agent.duty.pushed.is_some() => "Waits for a push".to_owned(),
        None => "Waits for a message".to_owned(),
    }
}

pub fn runs(duty: &Duty) -> String {
    let timer = duty.timer.map(on_timer);
    let pushed = duty
        .pushed
        .as_ref()
        .map(|prefix| format!("when a branch named {prefix} is pushed"));
    match (timer, pushed) {
        (Some(timer), Some(pushed)) => format!("{timer}, and {pushed}"),
        (Some(timer), None) => timer,
        (None, Some(pushed)) => capitalised(&pushed),
        (None, None) if duty.may_start > 0 => {
            "When an agent it started finishes or fails".to_owned()
        }
        (None, None) => "When it gets a message".to_owned(),
    }
}

pub fn on_timer(timer: Timer) -> String {
    match timer {
        Timer::Every { minutes: 60 } => "Every hour".to_owned(),
        Timer::Every { minutes } if minutes % 60 == 0 => format!("Every {} hours", minutes / 60),
        Timer::Every { minutes } => format!("Every {minutes} minutes"),
        Timer::Daily { minute_of_day } => {
            format!("Every day at {} UTC", minute_clock(minute_of_day))
        }
        Timer::Weekdays { minute_of_day } => {
            format!("Weekdays at {} UTC", minute_clock(minute_of_day))
        }
    }
}

fn capitalised(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|first| first.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

/// "harbour, orion". A folder is named after its last part, and also after its
/// machine if that is not enough to tell it from another.
pub fn places(places: &[Place], machine: impl Fn(&MachineId) -> String) -> String {
    if places.is_empty() {
        return "No folder".to_owned();
    }

    let names: Vec<String> = places
        .iter()
        .map(|place| {
            let short = |place: &Place| match &place.folder {
                Some(folder) => last_part(folder).to_owned(),
                None => machine(&place.machine),
            };
            let name = short(place);
            let is_shared = places
                .iter()
                .any(|other| other != place && short(other) == name);
            if is_shared && place.folder.is_some() {
                format!("{name} on {}", machine(&place.machine))
            } else {
                name
            }
        })
        .collect();
    names.join(", ")
}

pub fn last_part(path: &str) -> &str {
    let parts = path.trim_end_matches('/').rsplit('/');
    parts
        .into_iter()
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

pub fn may_start(count: u32) -> String {
    match count {
        0 => "No other agents".to_owned(),
        1 => "Up to 1 agent".to_owned(),
        _ => format!("Up to {count} agents"),
    }
}

/// "1.2 million", "14 million", "40 thousand" or "0".
pub fn tokens(count: u64) -> String {
    let (amount, unit) = amount(count);
    if unit.is_empty() {
        amount
    } else {
        format!("{amount} {unit}")
    }
}

/// "1.2 of 5 million".
pub fn tokens_of(used: u64, limit: u64) -> String {
    let (amount_used, unit_used) = amount(used);
    let (_, unit) = amount(limit);
    if used == 0 || unit_used == unit {
        format!("{amount_used} of {}", tokens(limit))
    } else {
        format!("{} of {}", tokens(used), tokens(limit))
    }
}

/// `None` if the tokens of every agent are known.
pub fn unknown_tokens(agents: usize) -> Option<String> {
    match agents {
        0 => None,
        1 => Some(
            "1 agent does not report its tokens. Its limit cannot be checked, and they are not in \
             the total."
                .to_owned(),
        ),
        _ => Some(format!(
            "{agents} agents do not report their tokens. Their limits cannot be checked, and they \
             are not in the total."
        )),
    }
}

fn amount(count: u64) -> (String, &'static str) {
    match count {
        0..THOUSAND => (count.to_string(), ""),
        THOUSAND..100_000 => ((count / THOUSAND).to_string(), "thousand"),
        _ => {
            let tenths = (count + MILLION / 20) / (MILLION / 10);
            let whole = tenths / 10;
            let rest = tenths % 10;
            let amount = if rest == 0 || whole >= 10 {
                ((count + MILLION / 2) / MILLION).to_string()
            } else {
                format!("{whole}.{rest}")
            };
            (amount, "million")
        }
    }
}

/// From 0 to 1.
pub fn share(used: u64, limit: u64) -> f32 {
    let thousandths = used.saturating_mul(THOUSAND) / limit.max(1);
    thousandths.min(THOUSAND) as f32 / THOUSAND as f32
}

pub fn ago(at: Timestamp, now: Timestamp) -> String {
    let past = now.0.saturating_sub(at.0);
    match past {
        0..MINUTE => "just now".to_owned(),
        MINUTE..HOUR => format!("{} min ago", past / MINUTE),
        HOUR..DAY => counted(past / HOUR, "hour"),
        _ => counted(past / DAY, "day"),
    }
}

fn counted(count: u64, unit: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// "22:00".
pub fn clock(at: Timestamp) -> String {
    utc(at).strftime("%H:%M").to_string()
}

pub fn minute_clock(minute_of_day: u32) -> String {
    format!("{:02}:{:02}", minute_of_day / 60, minute_of_day % 60)
}

/// The minute of the day of "7:30" or "07:30".
pub fn minute_of_day(clock: &str) -> Option<u32> {
    let (hour, minute) = clock.trim().split_once(':')?;
    let is_number = |part: &str| {
        (1..=2).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    if !is_number(hour) || !is_number(minute) {
        return None;
    }

    let (hour, minute): (u32, u32) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

/// "Today", "Yesterday" or "26 December".
pub fn day_name(at: Timestamp, now: Timestamp) -> String {
    match day(now).checked_sub(day(at)) {
        Some(0) => "Today".to_owned(),
        Some(1) => "Yesterday".to_owned(),
        _ => utc(at).strftime("%-d %B").to_string(),
    }
}

/// "Today at 20:00 UTC".
pub fn day_and_time(at: Timestamp, now: Timestamp) -> String {
    format!("{} at {} UTC", day_name(at, now), clock(at))
}

/// "Work and Home", or "Work, Home and Personal".
pub fn all_of(names: &[String]) -> String {
    match names {
        [names @ .., last] if !names.is_empty() => format!("{} and {last}", names.join(", ")),
        names => names.concat(),
    }
}

fn utc(at: Timestamp) -> ZonedDateTime {
    let milliseconds = i64::try_from(at.0).unwrap_or(i64::MAX);
    let at = Moment::from_millisecond(milliseconds).unwrap_or(Moment::MAX);
    at.to_zoned_datetime(TimeZone::UTC)
}

//! What the window says about a memory.

use jiff::{Timestamp as Moment, ZonedDateTime, civil::Date, tz::TimeZone};
use memory_protocol::memory::{By, Changed, Filed, Memory, Place, Tidied, Tidying};
use runtime_protocol::id::{ChatId, Timestamp};
use ui_appearance::times;

/// A piece of a sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Text(String),
    /// A chat that can be opened, by its title.
    Chat(ChatId, String),
}

/// What Runtime and the settings know, and memories only name by ID.
pub trait Names {
    /// `None` if the chat is gone, or not for this machine.
    fn chat(&self, chat: ChatId) -> Option<&str>;
    fn place(&self, place: Place) -> &str;
}

fn text(text: impl Into<String>) -> Part {
    Part::Text(text.into())
}

fn in_chat(before: &str, chat: ChatId, names: &impl Names) -> Vec<Part> {
    match names.chat(chat) {
        Some(title) => vec![
            text(format!("{before} in")),
            Part::Chat(chat, title.to_owned()),
        ],
        None => vec![text(format!("{before} in a chat that is gone"))],
    }
}

/// "you", or the title of the agent's chat.
pub fn by(by: By, names: &impl Names) -> String {
    match by {
        By::Person => "you".to_owned(),
        By::Agent(chat) => names.chat(chat).unwrap_or("an agent").to_owned(),
    }
}

/// As [`by`], at the start of a sentence.
fn who(by: By, names: &impl Names) -> String {
    match by {
        By::Person => "You".to_owned(),
        By::Agent(chat) => names.chat(chat).unwrap_or("An agent").to_owned(),
    }
}

/// "Work", or "harbour, Testing".
pub fn filed(filed: &Filed) -> String {
    format!("{}, {}", filed.subject, filed.heading)
}

pub fn learned(memory: &Memory, now: &ZonedDateTime, names: &impl Names) -> Vec<Part> {
    let learned = &memory.learned;
    let day = times::day(learned.at.0, now);
    match learned.by {
        By::Person => vec![text(format!("{day}, by you"))],
        By::Agent(chat) if learned.said_by_person => {
            let noted = format!("An agent noted that you said this on {day},");
            in_chat(&noted, chat, names)
        }
        By::Agent(chat) => in_chat(&format!("{day},"), chat, names),
    }
}

pub fn checked(memory: &Memory, now: &ZonedDateTime, names: &impl Names) -> Option<String> {
    let checked = memory.checked.as_ref()?;
    let clock = local(checked.at, now)?.strftime("%H:%M %Z").to_string();
    let day = match long_ago(checked.at, now)? {
        0 => "Today".to_owned(),
        1 => "Yesterday".to_owned(),
        _ => times::day(checked.at.0, now),
    };
    let by = by(checked.by, names);
    let note = checked.note.as_ref();
    let note = note.map_or_else(String::new, |note| format!(" {}", sentence(note)));
    Some(format!("{day} at {clock}, by {by}.{note}"))
}

pub fn used(memory: &Memory, now: &ZonedDateTime, names: &impl Names) -> Option<Vec<Part>> {
    let used = &memory.used;
    let last = used.chats.first()?;
    let times = match used.times {
        1 => "Once,".to_owned(),
        times => format!("{times} times, last"),
    };
    let known = names.chat(last.chat);
    Some(match known {
        Some(_) => in_chat(&times, last.chat, names),
        None => vec![text(format!("{times} {}", on_day(last.at, now)))],
    })
}

/// "today", "yesterday" or "on 12 December".
fn on_day(at: Timestamp, now: &ZonedDateTime) -> String {
    match long_ago(at, now) {
        Some(0) => "today".to_owned(),
        Some(1) => "yesterday".to_owned(),
        _ => format!("on {}", times::day(at.0, now)),
    }
}

/// "Today", "Yesterday" or "12 Dec", for the end of a row.
pub fn short_day(at: Timestamp, now: &ZonedDateTime) -> String {
    match long_ago(at, now) {
        Some(0) => "Today".to_owned(),
        Some(1) => "Yesterday".to_owned(),
        _ => short_date(at, now),
    }
}

/// "12 Dec", with the year if it is another one.
fn short_date(at: Timestamp, now: &ZonedDateTime) -> String {
    let Some(shown) = local(at, now) else {
        return String::new();
    };
    let format = if shown.year() == now.year() {
        "%-d %b"
    } else {
        "%-d %b %Y"
    };
    shown.strftime(format).to_string()
}

/// The date on which its text was last changed, here or in the app it came from.
pub fn last_changed(memory: &Memory, now: &ZonedDateTime) -> String {
    let changed = memory.imported_text_from;
    short_date(changed.unwrap_or_else(|| memory.text_from()), now)
}

/// What happened to a memory, newest first.
pub fn history(memory: &Memory, names: &impl Names) -> Vec<(Vec<Part>, Timestamp)> {
    let mut after = memory.text.as_str();
    let mut history = Vec::new();
    for change in memory.changes.iter().rev() {
        let who = who(change.by, names);
        let what = match &change.what {
            Changed::Text { before } => {
                let what = difference(before, after);
                after = before;
                what
            }
            Changed::Joined { count, before } => {
                after = before;
                format!("joined {} memories into this one", number(*count))
            }
            Changed::Filed { before } if before.place != memory.filed.place => {
                format!("moved this from {}", names.place(before.place))
            }
            Changed::Filed { before } => format!("moved this from {}", filed(before)),
            Changed::KeptInGroup => "kept this in its group".to_owned(),
            Changed::BroughtBack => "brought this back".to_owned(),
        };
        history.push((vec![text(format!("{who} {what}"))], change.at));
    }

    let learned = &memory.learned;
    let first = match learned.by {
        By::Person => vec![text("You added this")],
        By::Agent(chat) => in_chat("Learned", chat, names),
    };
    history.push((first, learned.at));
    history
}

/// "added “the 30 seconds”".
fn difference(before: &str, after: &str) -> String {
    let before: Vec<&str> = before.split_whitespace().collect();
    let after: Vec<&str> = after.split_whitespace().collect();
    let pairs = before.iter().zip(&after);
    let start = pairs.take_while(|(before, after)| before == after).count();
    let pairs = before[start..]
        .iter()
        .rev()
        .zip(after[start..].iter().rev());
    let end = pairs.take_while(|(before, after)| before == after).count();
    let gone = quoted(&before[start..before.len() - end]);
    let new = quoted(&after[start..after.len() - end]);
    match (gone, new) {
        (None, Some(new)) => format!("added {new}"),
        (Some(gone), None) => format!("removed {gone}"),
        (Some(gone), Some(new)) => format!("changed {gone} to {new}"),
        (None, None) => "changed the spacing".to_owned(),
    }
}

fn quoted(words: &[&str]) -> Option<String> {
    const LONGEST: usize = 60;
    let text = words.join(" ");
    if text.is_empty() {
        return None;
    }

    if text.chars().count() <= LONGEST {
        return Some(format!("“{text}”"));
    }

    let start: String = text.chars().take(LONGEST).collect();
    Some(format!("“{}…”", start.trim_end()))
}

/// "By Memory keeper, today: the sensor was replaced. Deleted for good on 27
/// January."
pub fn forgotten(memory: &Memory, now: &ZonedDateTime, names: &impl Names) -> Option<String> {
    let forgotten = memory.forgotten.as_ref()?;
    let by = by(forgotten.by, names);
    let day = match long_ago(forgotten.at, now)? {
        0 => "today".to_owned(),
        1 => "yesterday".to_owned(),
        _ => times::day(forgotten.at.0, now),
    };
    let reason = forgotten.reason.as_ref();
    let reason = reason.map_or_else(|| ".".to_owned(), |reason| format!(": {}", ended(reason)));
    let until = times::day(forgotten.until().0, now);
    Some(format!(
        "By {by}, {day}{reason} Deleted for good on {until}."
    ))
}

/// "Joined 4 memories about the image size limit into one."
pub fn tidied(tidied: &Tidied) -> String {
    let about = tidied.about.trim_end_matches('.');
    match tidied.what {
        Tidying::Joined { count, .. } => format!("Joined {count} memories about {about} into one."),
        Tidying::Forgot { count: 1 } => format!("Forgot 1 memory about {about}."),
        Tidying::Forgot { count } => format!("Forgot {count} memories about {about}."),
    }
}

/// What was tidied on the last day on which anything was, newest first, and what
/// to call that day.
pub fn last_tidied<'a>(
    tidied: impl Iterator<Item = &'a Tidied>,
    now: &ZonedDateTime,
) -> Option<(String, Vec<&'a Tidied>)> {
    let mut tidied: Vec<&Tidied> = tidied.collect();
    tidied.sort_by_key(|tidied| std::cmp::Reverse((tidied.at, tidied.id)));
    let day = date(tidied.first()?.at, now)?;
    let name = on_day(tidied.first()?.at, now);
    tidied.retain(|tidied| date(tidied.at, now) == Some(day));
    Some((name, tidied))
}

/// "since 15:20 UTC on 30 December".
pub fn since(at: Timestamp, now: &ZonedDateTime) -> String {
    let now = now.with_time_zone(TimeZone::UTC);
    format!(
        "since {} UTC on {}",
        clock(at, &now),
        times::day(at.0, &now)
    )
}

/// "02:04", for a place that names the time zone.
pub fn clock(at: Timestamp, now: &ZonedDateTime) -> String {
    local(at, now).map_or_else(String::new, |at| at.strftime("%H:%M").to_string())
}

pub fn count(memories: usize) -> String {
    let plural = if memories == 1 { "memory" } else { "memories" };
    format!("{memories} {plural}")
}

/// Starts with a capital letter and ends with a full stop.
pub fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    ended(&first.chain(letters).collect::<String>())
}

fn ended(text: &str) -> String {
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

fn number(count: usize) -> String {
    let words = [
        "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ];
    let word = count.checked_sub(2).and_then(|at| words.get(at));
    word.map_or_else(|| count.to_string(), |word| (*word).to_owned())
}

fn local(at: Timestamp, now: &ZonedDateTime) -> Option<ZonedDateTime> {
    let at = Moment::from_millisecond(i64::try_from(at.0).ok()?).ok()?;
    Some(at.to_zoned_datetime(now.time_zone().clone()))
}

fn date(at: Timestamp, now: &ZonedDateTime) -> Option<Date> {
    local(at, now).map(|at| at.date())
}

/// In days. The clock of another machine may be ahead, so it is never negative.
fn long_ago(at: Timestamp, now: &ZonedDateTime) -> Option<i32> {
    let date = date(at, now)?;
    Some((now.date() - date).get_days().max(0))
}

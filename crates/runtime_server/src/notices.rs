//! What there is to tell a person about a chat. Nothing here reads or writes.

use jiff::{ZonedDateTime, tz::TimeZone};
use runtime_log::OpenRequest;
use runtime_protocol::{
    id::{Mark, Position, Timestamp},
    log::{AcpSide, AgentExited, ChatPaused, Entry, Event, ExitCause, TurnOutcome},
    notifications::Level,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const ASKS: &str = "Mycelium Runtime asks: ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saying {
    /// The request of a question, and otherwise where the log ended.
    pub about: Mark,
    pub text: String,
    pub needs_person: bool,
    /// Whether it is over once its request is closed.
    pub is_question: bool,
    pub question: Option<Answerable>,
}

/// A question that can be answered with a button.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answerable {
    pub request: Mark,
    /// The `optionId`s.
    pub allow: String,
    pub reject: String,
}

pub fn is_wanted(level: Level, needs_person: bool) -> bool {
    match level {
        Level::Everything => true,
        Level::OnlyWhenNeeded => needs_person,
        Level::Nothing => false,
    }
}

/// Whether a chat that is not at work starts again without anybody.
pub fn goes_on_by_itself(
    has_work: bool,
    is_paused: bool,
    is_held: bool,
    is_summing_up: bool,
) -> bool {
    let has_work_to_begin = has_work && !is_paused && !is_held;
    has_work_to_begin || is_summing_up
}

/// What a chat's task has told, or passed over.
pub struct Told {
    looked_to: Mark,
    asked: Option<Position>,
    was_pause: bool,
}

impl Told {
    /// Nothing up to `newest` is ever told.
    pub fn new(newest: Mark) -> Self {
        Self {
            looked_to: newest,
            asked: None,
            was_pause: false,
        }
    }

    pub fn is_new(&self, newest: Mark) -> bool {
        newest != self.looked_to
    }

    /// Where the entries begin that were not looked at.
    pub fn since(&self) -> Mark {
        self.looked_to
    }

    pub fn pass_over(&mut self, newest: Mark) {
        self.looked_to = newest;
    }

    /// The newest open request, unless it was passed over or is the one told
    /// last. An older one is told again once those after it are closed, because
    /// what was told of it is gone from the screen.
    pub fn untold_request(&self, open: &[OpenRequest]) -> Option<Position> {
        let newest = open.iter().map(|open| open.position).max()?;
        let is_untold = newest > self.looked_to.position && self.asked != Some(newest);

        is_untold.then_some(newest)
    }

    /// What to say of the request in this entry, which is then the one told last.
    pub fn question(&mut self, entry: &Entry) -> Option<Saying> {
        self.asked = Some(entry.position);
        let Ok(Some(Event::AcpMessage(acp))) = entry.read() else {
            return None;
        };
        let message: Value = acp.message.read().ok()?;
        let params = &message["params"];
        let (text, question) = match acp.from {
            AcpSide::Runtime => (runtime_question(params)?, answerable(params, entry.mark())),
            AcpSide::Agent => {
                let asked = params["message"].as_str()?;
                (format!("Has a question: {asked}"), None)
            }
            AcpSide::Client => return None,
        };
        self.was_pause = false;

        Some(Saying {
            about: entry.mark(),
            text,
            needs_person: true,
            is_question: true,
            question,
        })
    }

    /// What to say of how the work ended. `entries` are those [`Told::since`]
    /// the last look, and `newest` is the last of them.
    pub fn ending(
        &mut self,
        entries: &[Entry],
        newest: Mark,
        is_failed: bool,
        now: Timestamp,
    ) -> Option<Saying> {
        self.looked_to = newest;
        let mut message = Message::default();
        let mut end = None;
        for entry in entries {
            let Ok(Some(event)) = entry.read() else {
                continue;
            };
            match event {
                Event::PromptQueued(_)
                | Event::PromptAccepted(_)
                | Event::TurnStarted(_)
                | Event::AgentStarting(_) => {
                    self.was_pause = false;
                }
                Event::AcpMessage(acp) if acp.from == AcpSide::Agent => {
                    if let Ok(said) = acp.message.read::<Value>() {
                        message.hear(&said["params"]["update"]);
                    }
                }
                Event::TurnEnded(turn) => {
                    let said = std::mem::take(&mut message);
                    end = Some(End::Turn(turn.outcome, said.text));
                }
                Event::ChatPaused(paused) => end = Some(End::Paused(paused)),
                Event::AgentExited(exit) if is_failed && is_failure(exit.cause) => {
                    end = Some(End::Exited(exit));
                }
                _ => {}
            }
        }

        let end = end?;
        let is_pause = matches!(end, End::Paused(_));
        if is_pause && self.was_pause {
            return None;
        }

        let needs_person = !matches!(end, End::Turn(TurnOutcome::Finished, _));
        let text = end.text(now)?;
        self.was_pause = is_pause;

        Some(Saying {
            about: newest,
            text,
            needs_person,
            is_question: false,
            question: None,
        })
    }
}

enum End {
    Turn(TurnOutcome, String),
    Paused(ChatPaused),
    Exited(AgentExited),
}

impl End {
    fn text(self, now: Timestamp) -> Option<String> {
        match self {
            Self::Turn(TurnOutcome::Finished, said) => {
                let line = said.lines().map(str::trim).find(|line| !line.is_empty());
                Some(match line {
                    Some(line) => format!("Finished: {line}"),
                    None => "Finished".to_owned(),
                })
            }
            Self::Turn(TurnOutcome::Stopped, _) => None,
            Self::Turn(TurnOutcome::CutShort { reason }, _) => {
                Some(format!("Stopped early: {reason}"))
            }
            Self::Turn(TurnOutcome::Failed { message }, _) => Some(format!("Failed: {message}")),
            Self::Turn(TurnOutcome::OutOfUsage { resets_at }, _) => {
                let time = resets_at.and_then(|time| Time::of(time, now));
                Some(match time {
                    Some(time) if time.is_today => format!("Out of usage until {}", time.clock),
                    Some(time) => format!("Out of usage until {} at {}", time.day, time.clock),
                    None => "Out of usage".to_owned(),
                })
            }
            Self::Paused(ChatPaused { until, detail }) => {
                let time = until.and_then(|time| Time::of(time, now));
                Some(match time {
                    Some(time) if time.is_today => {
                        format!("Out of usage. It continues at {}", time.clock)
                    }
                    Some(time) => {
                        format!(
                            "Out of usage. It continues on {} at {}",
                            time.day, time.clock
                        )
                    }
                    None => format!("Paused: {detail}"),
                })
            }
            Self::Exited(exit) => Some(format!("Failed: {}", exit.detail)),
        }
    }
}

fn is_failure(cause: ExitCause) -> bool {
    matches!(
        cause,
        ExitCause::Crashed
            | ExitCause::ModelNotOffered
            | ExitCause::SignedOut
            | ExitCause::NotInstalled
    )
}

struct Time {
    is_today: bool,
    day: String,
    clock: String,
}

impl Time {
    fn of(time: Timestamp, now: Timestamp) -> Option<Self> {
        let in_utc = |time: Timestamp| -> Option<ZonedDateTime> {
            let milliseconds = i64::try_from(time.0).ok()?;
            let time = jiff::Timestamp::from_millisecond(milliseconds).ok()?;
            Some(time.to_zoned_datetime(TimeZone::UTC))
        };
        let time = in_utc(time)?;
        let now = in_utc(now)?;

        Some(Self {
            is_today: time.date() == now.date(),
            day: time.strftime("%-d %B").to_string(),
            clock: time.strftime("%H:%M UTC").to_string(),
        })
    }
}

/// The last message of an agent, as far as it was read.
#[derive(Default)]
struct Message {
    id: Option<String>,
    text: String,
}

impl Message {
    fn hear(&mut self, update: &Value) {
        let kind = update["sessionUpdate"].as_str();
        if !matches!(kind, Some("agent_message_chunk" | "agent_message")) {
            return;
        }

        let id = update["messageId"].as_str().map(str::to_owned);
        if kind == Some("agent_message") || id != self.id {
            self.text.clear();
            self.id = id;
        }

        let content = &update["content"];
        let blocks = content
            .as_array()
            .map_or(std::slice::from_ref(content), Vec::as_slice);
        for block in blocks {
            self.text
                .push_str(block["text"].as_str().unwrap_or_default());
        }
    }
}

/// Changed no more than this, because a notification has buttons only if its
/// text is shown exactly as given.
fn runtime_question(params: &Value) -> Option<String> {
    let title = params["title"].as_str()?;
    let title = title.strip_prefix(ASKS).unwrap_or(title);
    let mut letters = title.chars();
    let first = letters.next()?.to_uppercase();
    let title = format!("{first}{}", letters.as_str());
    let description = params["description"].as_str().unwrap_or_default();
    if description.is_empty() {
        return Some(title);
    }

    let description = description.replace("\n\n", " ");
    Some(format!("{title} {description}"))
}

fn answerable(params: &Value, request: Mark) -> Option<Answerable> {
    let options = params["options"].as_array()?;
    let of_kind = |kind: &str| {
        let option = options.iter().find(|option| option["kind"] == kind)?;
        option["optionId"].as_str().map(str::to_owned)
    };

    Some(Answerable {
        request,
        allow: of_kind("allow_once")?,
        reject: of_kind("reject_once")?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use runtime_protocol::{
        id::{PromptId, Term},
        log::{AcpMessage, PromptAccepted, TurnEnded},
        raw::RawJson,
    };
    use serde_json::json;

    use super::*;

    /// 15:00 UTC on 1 January 2027.
    const NOW: Timestamp = Timestamp(1_798_815_600_000);
    const HOUR: u64 = 60 * 60 * 1000;

    fn mark(position: u64) -> Mark {
        Mark {
            position: Position(position),
            term: Term::FIRST,
        }
    }

    fn entry(position: u64, event: impl Into<Event>) -> Entry {
        let event = event.into();
        Entry {
            position: Position(position),
            term: Term::FIRST,
            at: NOW,
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        }
    }

    fn entries(events: impl IntoIterator<Item = Event>) -> Vec<Entry> {
        let numbered = (2..).zip(events);
        numbered
            .map(|(position, event)| entry(position, event))
            .collect()
    }

    fn acp(from: AcpSide, message: Value) -> Event {
        let message = RawJson::of(&message).unwrap();
        AcpMessage { from, message }.into()
    }

    fn says(message: &str, text: &str) -> Event {
        let update = json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": message,
            "content": { "type": "text", "text": text },
        });
        acp(
            AcpSide::Agent,
            json!({ "method": "session/update", "params": { "update": update } }),
        )
    }

    fn turn(outcome: TurnOutcome) -> Event {
        TurnEnded {
            outcome,
            tokens: None,
        }
        .into()
    }

    fn paused(until: Option<u64>, detail: &str) -> Event {
        ChatPaused {
            until: until.map(Timestamp),
            detail: detail.to_owned(),
        }
        .into()
    }

    fn exited(cause: ExitCause) -> Event {
        AgentExited {
            cause,
            detail: "It broke.".to_owned(),
        }
        .into()
    }

    fn told(events: impl IntoIterator<Item = Event>, is_failed: bool) -> Option<String> {
        let entries = entries(events);
        let saying = Told::new(mark(1)).ending(&entries, mark(9), is_failed, NOW);
        saying.map(|saying| saying.text)
    }

    #[test]
    fn a_finished_turn_is_told_with_the_first_line_of_the_last_message() {
        let events = [
            says("m1", "Looking."),
            says("m2", "\n\nAll tests "),
            says("m2", "pass.\nMore."),
            turn(TurnOutcome::Finished),
        ];

        assert_eq!(told(events, false).unwrap(), "Finished: All tests pass.");
        let silent = [turn(TurnOutcome::Finished)];
        assert_eq!(told(silent, false).unwrap(), "Finished");
    }

    #[test]
    fn a_turn_that_a_person_stopped_is_not_told() {
        assert_eq!(told([turn(TurnOutcome::Stopped)], false), None);
    }

    #[test]
    fn a_turn_that_ended_badly_is_told_with_its_reason() {
        let reason = "The model declined.".to_owned();
        let cut_short = turn(TurnOutcome::CutShort { reason });
        assert_eq!(
            told([cut_short], false).unwrap(),
            "Stopped early: The model declined."
        );

        let message = "No answer.".to_owned();
        let failed = turn(TurnOutcome::Failed { message });
        assert_eq!(told([failed], true).unwrap(), "Failed: No answer.");
    }

    #[test]
    fn times_are_in_utc_and_name_the_day_if_it_is_not_today() {
        let out = |hours: u64| {
            turn(TurnOutcome::OutOfUsage {
                resets_at: Some(Timestamp(NOW.0 + hours * HOUR)),
            })
        };

        assert_eq!(
            told([out(1)], false).unwrap(),
            "Out of usage until 16:00 UTC"
        );
        assert_eq!(
            told([out(24)], false).unwrap(),
            "Out of usage until 2 January at 15:00 UTC"
        );
        let unknown = turn(TurnOutcome::OutOfUsage { resets_at: None });
        assert_eq!(told([unknown], false).unwrap(), "Out of usage");
        assert_eq!(
            told([paused(Some(NOW.0 + HOUR), "")], false).unwrap(),
            "Out of usage. It continues at 16:00 UTC"
        );
        assert_eq!(
            told([paused(Some(NOW.0 + 24 * HOUR), "")], false).unwrap(),
            "Out of usage. It continues on 2 January at 15:00 UTC"
        );
    }

    #[test]
    fn a_reworded_pause_is_no_news_until_something_was_tried() {
        let mut told = Told::new(mark(1));
        let first = [entry(2, paused(None, "Sign in."))];
        let saying = told.ending(&first, mark(2), false, NOW).unwrap();
        assert_eq!(saying.text, "Paused: Sign in.");
        assert!(saying.needs_person);

        let reworded = [entry(3, paused(None, "Sign in again."))];
        assert_eq!(told.ending(&reworded, mark(3), false, NOW), None);

        let accepted = PromptAccepted {
            prompt: PromptId::generate(),
            message_id: "m1".to_owned(),
        };
        let tried = [
            entry(4, accepted),
            entry(5, paused(None, "Still signed out.")),
        ];
        assert!(told.ending(&tried, mark(5), false, NOW).is_some());
    }

    #[test]
    fn an_agent_that_ended_is_told_only_if_the_chat_failed_because_of_it() {
        assert_eq!(
            told([exited(ExitCause::Crashed)], true).unwrap(),
            "Failed: It broke."
        );
        assert_eq!(told([exited(ExitCause::Crashed)], false), None);
        assert_eq!(told([exited(ExitCause::Interrupted)], true), None);
        let finished = [turn(TurnOutcome::Finished), exited(ExitCause::Stopped)];
        assert_eq!(told(finished, false).unwrap(), "Finished");
        let finished = [turn(TurnOutcome::Finished), exited(ExitCause::Interrupted)];
        assert_eq!(told(finished, false).unwrap(), "Finished");
        let finished = [turn(TurnOutcome::Finished), exited(ExitCause::Crashed)];
        assert_eq!(told(finished, false).unwrap(), "Finished");
    }

    #[test]
    fn a_question_of_runtime_has_its_two_options() {
        let params = json!({
            "title": "Mycelium Runtime asks: may this chat open example.com?",
            "description": "Not listed.\n\nAsk again later.",
            "options": [
                { "optionId": "once", "kind": "allow_once" },
                { "optionId": "no", "kind": "reject_once" },
            ],
        });
        let message =
            json!({ "id": "1", "method": "session/request_permission", "params": params });

        let asked = entry(4, acp(AcpSide::Runtime, message));
        let saying = Told::new(mark(1)).question(&asked).unwrap();

        assert_eq!(
            saying.text,
            "May this chat open example.com? Not listed. Ask again later."
        );
        assert_eq!(
            saying.question,
            Some(Answerable {
                request: mark(4),
                allow: "once".to_owned(),
                reject: "no".to_owned(),
            })
        );
    }

    #[test]
    fn a_question_of_the_agent_has_no_buttons() {
        let message = json!({
            "id": "1", "method": "elicitation/create", "params": { "message": "Which branch?" },
        });

        let asked = entry(4, acp(AcpSide::Agent, message));
        let saying = Told::new(mark(1)).question(&asked).unwrap();

        assert_eq!(saying.text, "Has a question: Which branch?");
        assert!(saying.is_question);
        assert_eq!(saying.question, None);
    }

    #[test]
    fn the_newest_request_is_told_once_and_an_older_one_again_after_it_closed() {
        let open = |positions: &[u64]| -> Vec<OpenRequest> {
            let requests = positions.iter().map(|position| OpenRequest {
                request: json!(position),
                position: Position(*position),
            });
            requests.collect()
        };
        let mut told = Told::new(mark(3));
        assert_eq!(told.untold_request(&open(&[2])), None);
        assert_eq!(told.untold_request(&open(&[2, 4, 5])), Some(Position(5)));

        let message = json!({ "id": "1", "method": "x", "params": { "message": "?" } });
        told.question(&entry(5, acp(AcpSide::Agent, message)));

        assert_eq!(told.untold_request(&open(&[2, 4, 5])), None);
        assert_eq!(told.untold_request(&open(&[4, 6])), Some(Position(6)));
        assert_eq!(told.untold_request(&open(&[2, 4])), Some(Position(4)));
        assert_eq!(told.untold_request(&open(&[2])), None);
    }

    #[test]
    fn each_level_leaves_out_what_it_says() {
        assert!(is_wanted(Level::Everything, false));
        assert!(!is_wanted(Level::OnlyWhenNeeded, false));
        assert!(is_wanted(Level::OnlyWhenNeeded, true));
        assert!(!is_wanted(Level::Nothing, true));
    }

    #[test]
    fn a_chat_with_work_goes_on_unless_it_is_paused_or_held() {
        assert!(goes_on_by_itself(true, false, false, false));
        assert!(!goes_on_by_itself(true, true, false, false));
        assert!(!goes_on_by_itself(true, false, true, false));
        assert!(!goes_on_by_itself(false, false, false, false));
        assert!(goes_on_by_itself(false, false, false, true));
    }
}

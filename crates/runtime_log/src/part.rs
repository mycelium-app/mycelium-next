//! A chat read from its newest end, in parts, each with what still counts from before it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use runtime_protocol::{
    command::{Context, Earlier},
    id::{ChatId, Mark, Position, Term},
    log::Entry,
};
use rusqlite::Connection;
use serde_json::Value;

use crate::{
    acp::{Mention, TextId, ToolCallStatus, mention},
    error::{Error, Result},
    line::{Line, TermEntries},
    log::{Log, Page},
    rows::{self, ChatKey},
    state::ChatState,
};

const LARGEST_PART_BYTES: u64 = 512 * 1024;

/// The newest entries of a chat, and everything about them as of the same moment.
#[derive(Clone, Debug, PartialEq)]
pub struct NewestPart {
    pub page: Page,
    pub context: Context,
    pub state: ChatState,
}

impl Log {
    /// The newest `count` entries: fewer when they are large, and more if a question that is
    /// still open is older.
    pub fn newest_part(&self, chat: ChatId, count: u32) -> Result<NewestPart> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let terms = rows::read_terms(reader, key)?;
            let state = rows::read_state(reader, key)?;
            let line = Line::main(&terms);
            let first = first_of_newest(reader, key, &line, count)?;
            let asked = state.open_requests.iter().map(|open| open.position).min();
            let first = asked.map_or(first, |asked| asked.min(first));
            let (entries, context) = read_part(reader, key, &terms, &line, &line, first)?;
            let page = Page {
                after: before(&line, first),
                entries,
                newest: state.newest,
            };
            Ok(NewestPart {
                page,
                context,
                state,
            })
        })
    }

    /// The `count` entries right before `end`, or fewer when they are large, but at least one
    /// unless `end` is the chat's first. With `back_to` it goes on until that entry, however
    /// many that takes. Fails with [`Error::EntryNotFound`] if either is no longer part of the
    /// chat.
    pub fn earlier_part(
        &self,
        chat: ChatId,
        end: Mark,
        count: u32,
        back_to: Option<Mark>,
    ) -> Result<Earlier> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let terms = rows::read_terms(reader, key)?;
            let main = Line::main(&terms);
            if let Some(gone) = [Some(end), back_to]
                .into_iter()
                .flatten()
                .find(|mark| !main.holds(*mark))
            {
                return Err(Error::EntryNotFound(gone));
            }

            let line = Line::ending_at(before(&main, end.position), &terms);
            let first = first_of_newest(reader, key, &line, count.max(1))?;
            let first = back_to.map_or(first, |mark| mark.position.min(first));
            let (entries, context) = read_part(reader, key, &terms, &main, &line, first)?;
            Ok(Earlier { entries, context })
        })
    }
}

fn before(line: &Line, position: Position) -> Option<Mark> {
    line.mark_at(Position(position.0.saturating_sub(1)))
}

/// Where the newest `count` entries of the line begin, or fewer if they are large. The
/// position after the line for none.
fn first_of_newest(
    connection: &Connection,
    key: ChatKey,
    line: &Line,
    count: u32,
) -> Result<Position> {
    let mut first = line
        .tip()
        .map_or(Position::FIRST, |tip| tip.position.next());
    let (mut left, mut bytes) = (count, 0);
    rows::visit_sizes_backwards(connection, key, line.after(None), |position, size| {
        bytes += size;
        let is_one_too_many = left == 0 || (left < count && bytes > LARGEST_PART_BYTES);
        if is_one_too_many {
            return false;
        }

        left -= 1;
        first = position;
        true
    })?;
    Ok(first)
}

/// The entries of the line from `first` on, and what counts of those before for a reader that
/// knows the rest of the main line too.
fn read_part(
    connection: &Connection,
    key: ChatKey,
    terms: &BTreeMap<Term, TermEntries>,
    main: &Line,
    line: &Line,
    first: Position,
) -> Result<(Vec<Entry>, Context)> {
    let last_before = before(line, first);
    let mut entries = Vec::new();
    let part = line.after(last_before.map(|mark| mark.position));
    rows::visit_entries(connection, key, part, |entry| {
        entries.push(entry);
        true
    })?;

    let earlier = Line::ending_at(last_before, terms);
    let mut choices = Choices::default();
    rows::visit_kinds(
        connection,
        key,
        earlier.after(None),
        |position, kind, prompt| {
            choices.apply(position, kind, prompt);
        },
    )?;
    let mut process = Process::default();
    let messages = earlier.after(choices.process_changed);
    rows::visit_messages(connection, key, messages, |position, data| {
        process.apply(position, data);
    })?;

    let after = last_before.map(|mark| mark.position);
    let (mut turn_goes_on, mut next_process) = (true, None);
    rows::visit_kinds(connection, key, main.after(after), |position, kind, _| {
        let ends_process = changes_process(kind);
        turn_goes_on &= kind != "turn_ended" && !ends_process;
        if ends_process {
            next_process.get_or_insert(position);
        }
    })?;
    let of_process = match next_process {
        Some(next) => &Line::ending_at(main.mark_at(next), terms),
        None => main,
    };
    let mut later = Later::default();
    rows::visit_messages(connection, key, of_process.after(after), |_, data| {
        later.apply(data);
    })?;

    let turn_began = choices.turn_began().filter(|_| turn_goes_on);
    let mut still_count = choices.still_count();
    still_count.extend(process.goes_on(turn_began, later));
    let mut context = Vec::with_capacity(still_count.len());
    for mark in still_count.into_iter().filter_map(|it| earlier.mark_at(it)) {
        context.extend(rows::read_entry(connection, key, mark)?);
    }

    let context = Context {
        entries: context,
        has_earlier: last_before.is_some(),
    };
    Ok((entries, context))
}

/// No message, tool call or question goes on after such an entry.
fn changes_process(kind: &str) -> bool {
    matches!(kind, "agent_starting" | "agent_exited" | "chat_moved")
}

/// What the kinds of the entries say, without their data.
#[derive(Default)]
struct Choices {
    newest: HashMap<String, Position>,
    /// Prompts that no agent has, oldest first.
    waiting: Vec<(String, Position)>,
    /// The prompts of the turn that goes on.
    accepted: Vec<Position>,
    /// Where a turn that goes on began, if the agent began it by itself.
    own_turn: Option<Position>,
    /// Where a turn or an agent last started, and what had chosen its route.
    started: Option<(Position, Option<Position>)>,
    process_changed: Option<Position>,
}

impl Choices {
    fn apply(&mut self, position: Position, kind: &str, prompt: Option<&str>) {
        match (kind, prompt) {
            ("prompt_queued", Some(prompt)) => self.waiting.push((prompt.to_owned(), position)),
            ("prompt_withdrawn", Some(prompt)) => self.stop_waiting(prompt),
            ("prompt_accepted", Some(prompt)) => {
                self.stop_waiting(prompt);
                if self.accepted.is_empty() {
                    self.started = Some((position, self.newest_of("route_changed")));
                }

                self.accepted.push(position);
                self.own_turn = None;
            }
            ("turn_started", _) if self.accepted.is_empty() => {
                self.own_turn.get_or_insert(position);
            }
            ("turn_ended", _) => {
                self.accepted.clear();
                self.own_turn = None;
            }
            ("agent_starting", _) => {
                self.started = Some((position, self.newest_of("route_changed")));
            }
            _ => {}
        }

        if changes_process(kind) {
            self.own_turn = None;
            self.process_changed = Some(position);
        }

        self.newest.insert(kind.to_owned(), position);
    }

    fn stop_waiting(&mut self, prompt: &str) {
        self.waiting.retain(|(waiting, _)| waiting != prompt);
    }

    fn newest_of(&self, kind: &str) -> Option<Position> {
        self.newest.get(kind).copied()
    }

    /// `None` if no turn goes on. An agent that went away ends what its messages say too.
    fn turn_began(&self) -> Option<Position> {
        let began = self.accepted.first().copied().or(self.own_turn)?;
        Some(self.process_changed.map_or(began, |it| it.max(began)))
    }

    fn still_count(&self) -> BTreeSet<Position> {
        let newest_after = |kind: &str, others: &[&str]| {
            let others = others.iter().map(|other| self.newest_of(other)).max();
            self.newest_of(kind)
                .filter(|position| others.flatten() < Some(*position))
        };
        let (started, its_route) = self.started.unzip();
        let ended = self.newest_of("turn_ended");
        let ended = ended.filter(|ended| self.accepted.is_empty() && started < Some(*ended));
        let kept = [
            self.newest_of("chat_created"),
            self.newest_of("route_changed"),
            self.newest_of("place_changed"),
            self.newest_of("limits_changed"),
            self.newest_of("repository_chosen"),
            newest_after("repository_cloned", &["repository_chosen"]),
            newest_after("chat_paused", &["repository_chosen"]),
            self.newest_of("agent_starting"),
            newest_after("agent_exited", &["agent_starting", "chat_moved"]),
            started,
            its_route.flatten(),
            ended,
            self.own_turn,
        ];
        let waiting = self.waiting.iter().map(|(_, position)| *position);
        let kept = kept.into_iter().flatten();
        kept.chain(waiting)
            .chain(self.accepted.iter().copied())
            .collect()
    }
}

/// What the messages of one agent process say, by the entries that said it.
#[derive(Default)]
struct Process {
    texts: HashMap<TextId, Vec<Position>>,
    newest_answer: Option<(TextId, Position)>,
    newest_thought: Option<(TextId, Position)>,
    tools: HashMap<String, Tool>,
    questions: Vec<(Value, Position)>,
}

struct Tool {
    began: Position,
    /// The entry that last set each field.
    fields: HashMap<String, Position>,
    /// Content that was added since it was last replaced.
    added: Vec<Position>,
    is_finished: bool,
}

impl Tool {
    fn began(position: Position) -> Self {
        Self {
            began: position,
            fields: HashMap::new(),
            added: Vec::new(),
            is_finished: false,
        }
    }

    fn set_by(&self) -> impl Iterator<Item = Position> + '_ {
        let fields = self.fields.values().copied();
        fields.chain(self.added.iter().copied()).chain([self.began])
    }
}

impl Process {
    fn apply(&mut self, position: Position, data: &str) {
        match mention(data) {
            Some(Mention::Asked { request }) => self.questions.push((request, position)),
            Some(Mention::Settled { request }) => {
                self.questions.retain(|(open, _)| *open != request);
            }
            Some(Mention::Text { message, replaces }) => {
                let newest = if message.is_thought {
                    &mut self.newest_thought
                } else {
                    &mut self.newest_answer
                };
                *newest = Some((message.clone(), position));
                let positions = self.texts.entry(message).or_default();
                if replaces {
                    positions.truncate(1);
                }

                positions.push(position);
            }
            Some(Mention::Tool {
                tool_call,
                fields,
                status,
            }) => {
                let tool = self.tools.entry(tool_call);
                let tool = tool.or_insert_with(|| Tool::began(position));
                match status {
                    ToolCallStatus::Finished => tool.is_finished = true,
                    ToolCallStatus::Unfinished => tool.is_finished = false,
                    ToolCallStatus::NotSaid => {}
                }

                if fields.iter().any(|field| field == "content") {
                    tool.added.clear();
                }

                let fields = fields.into_iter().map(|field| (field, position));
                tool.fields.extend(fields);
            }
            Some(Mention::ToolContent { tool_call }) => {
                let tool = self.tools.entry(tool_call);
                let tool = tool.or_insert_with(|| Tool::began(position));
                tool.added.push(position);
            }
            None => {}
        }
    }

    /// The entries of every message, tool call and question that goes on in `later`, or may
    /// do so after it. `turn_began` is where a turn began that is not over yet.
    fn goes_on(&self, turn_began: Option<Position>, mut later: Later) -> BTreeSet<Position> {
        for newest in [&self.newest_answer, &self.newest_thought] {
            if let Some((text, position)) = newest
                && turn_began.is_some_and(|began| began < *position)
                && !later.has_kind_of(text)
            {
                later.texts.insert(text.clone());
            }
        }

        let texts = later.texts.iter().filter_map(|text| self.texts.get(text));
        let tools = self
            .tools
            .iter()
            .filter(|(id, tool)| !tool.is_finished || later.tools.contains(*id));
        let questions = self.questions.iter().map(|(_, position)| *position);
        texts
            .flatten()
            .copied()
            .chain(tools.flat_map(|(_, tool)| tool.set_by()))
            .chain(questions)
            .collect()
    }
}

/// What later messages of the same agent process add to.
#[derive(Default)]
struct Later {
    texts: HashSet<TextId>,
    tools: HashSet<String>,
}

impl Later {
    fn apply(&mut self, data: &str) {
        match mention(data) {
            Some(Mention::Text { message, .. }) => {
                self.texts.insert(message);
            }
            Some(Mention::Tool { tool_call, .. } | Mention::ToolContent { tool_call }) => {
                self.tools.insert(tool_call);
            }
            _ => {}
        }
    }

    fn has_kind_of(&self, text: &TextId) -> bool {
        let mut texts = self.texts.iter();
        texts.any(|other| other.is_thought == text.is_thought)
    }
}

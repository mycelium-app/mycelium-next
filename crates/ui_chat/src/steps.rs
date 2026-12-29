//! What an agent did between two messages, as one line.

use std::{collections::BTreeSet, ops::Range};

use agent_client_protocol::v2::schema::ToolKind;

use crate::transcript::{Item, Tool, ToolState};

/// The steps in a row that the item at `index` is one of.
pub fn around(items: &[Item], index: usize) -> Option<Range<usize>> {
    is_step(items.get(index)?).then(|| {
        let after = items[index..].iter();
        let end = index + after.take_while(|item| is_step(item)).count();
        start_before(items, index)..end
    })
}

/// Where the steps directly before `index` begin, or `index` if there are none.
pub fn start_before(items: &[Item], index: usize) -> usize {
    let before = items[..index].iter().rev();
    index - before.take_while(|item| is_step(item)).count()
}

fn is_step(item: &Item) -> bool {
    matches!(item, Item::Tool(_) | Item::Thought(_))
}

/// Whether the item is a step that has ended. A thought ends when something
/// follows it.
pub fn is_finished(items: &[Item], index: usize) -> bool {
    match &items[index] {
        Item::Tool(tool) => tool.state != ToolState::Running,
        Item::Thought(_) => index + 1 < items.len(),
        _ => false,
    }
}

/// Whether a finished step comes earlier among the steps before `index`.
pub fn follows_finished(items: &[Item], index: usize) -> bool {
    (0..index)
        .rev()
        .take_while(|index| is_step(&items[*index]))
        .any(|index| is_finished(items, index))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Summary {
    pub text: String,
    pub went_well: bool,
}

/// Says what these steps did, in the order in which each kind of step came first.
pub fn summary<'a>(steps: impl Iterator<Item = &'a Item>) -> Summary {
    let tools: Vec<&Tool> = steps
        .filter_map(|step| match step {
            Item::Tool(tool) => Some(tool),
            _ => None,
        })
        .collect();
    let mut done: Vec<(Deed, BTreeSet<&str>, usize)> = Vec::new();
    for tool in tools.iter().filter(|tool| tool.state == ToolState::Done) {
        let deed = Deed::of(&tool.kind);
        match done.iter_mut().find(|(known, ..)| *known == deed) {
            Some((_, titles, count)) => {
                titles.insert(&tool.title);
                *count += 1;
            }
            None => done.push((deed, BTreeSet::from([tool.title.as_str()]), 1)),
        }
    }

    let done = done.iter().map(|(deed, titles, count)| match deed {
        Deed::Read | Deed::Edited | Deed::Deleted | Deed::Moved => deed.tell(titles.len()),
        Deed::Searched | Deed::Ran | Deed::Fetched | Deed::Used => deed.tell(*count),
    });
    let ended = [
        (ToolState::Failed, "failed"),
        (ToolState::Cancelled, "cancelled"),
        (ToolState::Unknown, "may not have finished"),
    ];
    let ended = ended.into_iter().filter_map(|(state, text)| {
        let count = tools.iter().filter(|tool| tool.state == state).count();
        (count > 0).then(|| format!("{count} {text}"))
    });
    let text = done.chain(ended).collect::<Vec<_>>().join(", ");
    Summary {
        text: match text.chars().next() {
            Some(first) => first.to_uppercase().chain(text.chars().skip(1)).collect(),
            None => "Thoughts".to_owned(),
        },
        went_well: tools.iter().all(|tool| tool.state == ToolState::Done),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Deed {
    Read,
    Edited,
    Deleted,
    Moved,
    Searched,
    Ran,
    Fetched,
    Used,
}

impl Deed {
    fn of(kind: &ToolKind) -> Self {
        match kind {
            ToolKind::Read => Self::Read,
            ToolKind::Edit => Self::Edited,
            ToolKind::Delete => Self::Deleted,
            ToolKind::Move => Self::Moved,
            ToolKind::Search => Self::Searched,
            ToolKind::Execute => Self::Ran,
            ToolKind::Fetch => Self::Fetched,
            _ => Self::Used,
        }
    }

    fn tell(self, count: usize) -> String {
        let (deed, one, more) = match self {
            Self::Read => ("read", "file", "files"),
            Self::Edited => ("edited", "file", "files"),
            Self::Deleted => ("deleted", "file", "files"),
            Self::Moved => ("moved", "file", "files"),
            Self::Searched => ("searched", "time", "times"),
            Self::Ran => ("ran", "command", "commands"),
            Self::Fetched => ("fetched", "page", "pages"),
            Self::Used => ("used", "tool", "tools"),
        };
        match (self, count) {
            (Self::Searched, 1) => deed.to_owned(),
            (_, 1) => format!("{deed} 1 {one}"),
            _ => format!("{deed} {count} {more}"),
        }
    }
}

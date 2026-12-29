use std::collections::BTreeMap;

use runtime_protocol::id::{Mark, Position, Term};
use serde::{Deserialize, Serialize};

/// The entries one owner wrote: from the one after `after` up to `last`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermEntries {
    pub after: Option<Mark>,
    pub last: Position,
}

impl TermEntries {
    pub(crate) fn contains(&self, position: Position) -> bool {
        self.after.is_none_or(|after| position > after.position)
            && (Position::FIRST..=self.last).contains(&position)
    }
}

/// The part of one term that belongs to a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub term: Term,
    pub first: Position,
    pub last: Position,
}

/// A run of entries from the first to a last one, in order and without gaps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line(Vec<Segment>);

impl Line {
    /// The chat as its newest owner has it. What an earlier owner wrote past
    /// the point where the next one took over is not on it.
    pub fn main(terms: &BTreeMap<Term, TermEntries>) -> Self {
        let tip = terms.last_key_value().map(|(term, entries)| Mark {
            position: entries.last,
            term: *term,
        });
        Self::ending_at(tip, terms)
    }

    pub fn ending_at(tip: Option<Mark>, terms: &BTreeMap<Term, TermEntries>) -> Self {
        let mut segments = Vec::new();
        let mut end = tip;
        while let Some(mark) = end {
            let Some(entries) = terms.get(&mark.term) else {
                break;
            };
            let first = first_after(entries.after);
            if mark.position >= first {
                segments.push(Segment {
                    term: mark.term,
                    first,
                    last: mark.position,
                });
            }

            end = entries.after;
        }

        segments.reverse();
        Self(segments)
    }

    pub fn tip(&self) -> Option<Mark> {
        self.0.last().map(|segment| Mark {
            position: segment.last,
            term: segment.term,
        })
    }

    pub fn mark_at(&self, position: Position) -> Option<Mark> {
        self.0
            .iter()
            .find(|segment| (segment.first..=segment.last).contains(&position))
            .map(|segment| Mark {
                position,
                term: segment.term,
            })
    }

    pub fn holds(&self, mark: Mark) -> bool {
        self.mark_at(mark.position) == Some(mark)
    }

    /// The last entry that this line shares with the line that ends at `mark`.
    pub fn shared_with(&self, mark: Mark, terms: &BTreeMap<Term, TermEntries>) -> Option<Mark> {
        let other = Self::ending_at(Some(mark), terms);
        other.0.iter().rev().find_map(|theirs| {
            let ours = self.0.iter().find(|ours| ours.term == theirs.term)?;
            Some(Mark {
                position: ours.last.min(theirs.last),
                term: theirs.term,
            })
        })
    }

    /// The parts of the line after `position`.
    pub fn after(&self, position: Option<Position>) -> impl Iterator<Item = Segment> + '_ {
        let first = position.map_or(Position::FIRST, Position::next);
        self.0.iter().filter_map(move |segment| {
            (segment.last >= first).then_some(Segment {
                first: segment.first.max(first),
                ..*segment
            })
        })
    }
}

pub fn first_after(after: Option<Mark>) -> Position {
    after.map_or(Position::FIRST, |mark| mark.position.next())
}

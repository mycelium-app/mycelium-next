use std::ops::Range;

use runtime_protocol::search::Extract;

pub const MATCH_BEGINS: char = '\u{1}';
pub const MATCH_ENDS: char = '\u{2}';

const MOST_BEFORE_THE_MATCH: usize = 60;
const LONGEST: usize = 240;

/// Neither the marks nor a null byte, at which SQLite would stop reading.
pub fn without_marks(text: &str) -> String {
    text.replace([MATCH_BEGINS, MATCH_ENDS, '\0'], " ")
}

/// Searches for texts that have every word of `text`, or a word that begins
/// with it. `None` if there is no word.
pub fn query(text: &str) -> Option<String> {
    let words: Vec<_> = text
        .split(|character: char| character.is_whitespace() || character == '\0')
        .filter(|word| !word.is_empty())
        .map(|word| format!("\"{}\"*", word.replace('"', "\"\"")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// Reads a text whose matches are between marks.
pub fn around_first_match(marked: &str) -> Extract {
    let mut text = String::with_capacity(marked.len());
    let mut matches: Vec<Range<usize>> = Vec::new();
    for character in marked.chars() {
        match character {
            MATCH_BEGINS => matches.push(text.len()..text.len()),
            MATCH_ENDS => {
                if let Some(open) = matches.last_mut() {
                    open.end = text.len();
                }
            }
            '\n' | '\r' | '\t' => text.push(' '),
            character => text.push(character),
        }
    }

    let first = matches.first().cloned().unwrap_or_default();
    let start = start_before(&text, first.start);
    let end = end_after(&text, start, first.end);
    let matches = matches
        .into_iter()
        .filter(|found| found.start < end)
        .map(|found| found.start - start..found.end.min(end) - start)
        .collect();
    Extract {
        text: text[start..end].to_owned(),
        matches,
    }
}

/// Starts at a word, unless one long word leads up to the match.
fn start_before(text: &str, first: usize) -> usize {
    let mut before = text[..first].char_indices().rev();
    let Some((start, _)) = before.nth(MOST_BEFORE_THE_MATCH - 1) else {
        return 0;
    };
    let lead = &text[start..first];
    match lead.find(char::is_whitespace) {
        Some(space) => first - lead[space..].trim_start().len(),
        None => start,
    }
}

/// Ends after a word, unless that would cut into the first match.
fn end_after(text: &str, start: usize, first_match_ends: usize) -> usize {
    let Some((length, _)) = text[start..].char_indices().nth(LONGEST) else {
        return text.len();
    };
    let end = start + length;
    if first_match_ends >= end {
        return end;
    }

    let last_space = text[first_match_ends..end].rfind(char::is_whitespace);
    last_space.map_or(end, |space| first_match_ends + space)
}

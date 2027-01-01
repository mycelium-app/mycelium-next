//! Words of others in what a person reads before allowing something.

/// On one line of at most `longest` characters, without any that are not seen. `None` if
/// nothing is left.
pub fn one_line(text: &str, longest: usize) -> Option<String> {
    let seen = text
        .chars()
        .map(|it| if it.is_whitespace() { ' ' } else { it })
        .filter(|it| !is_unseen(*it));
    let seen: String = seen.collect();
    let words: Vec<_> = seen.split_whitespace().collect();
    let line = words.join(" ");
    if line.chars().count() <= longest {
        return (!line.is_empty()).then_some(line);
    }

    let start: String = line.chars().take(longest - 1).collect();
    Some(format!("{}…", start.trim_end()))
}

pub fn capitalised(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().into_iter().flat_map(char::to_uppercase);
    first.chain(letters.clone()).collect()
}

/// The same text, with a code in place of each character that is not seen or that breaks
/// the line.
pub fn all_seen(text: &str) -> String {
    let mut seen = String::with_capacity(text.len());
    for letter in text.chars() {
        if is_unseen(letter) {
            seen.extend(letter.escape_unicode());
        } else {
            seen.push(letter);
        }
    }

    seen
}

/// Whether it shows nothing, breaks the line or changes the direction of the text. The
/// joiners are left out, because some languages need them.
fn is_unseen(letter: char) -> bool {
    letter.is_control()
        || matches!(
            letter,
            '\u{ad}'
                | '\u{61c}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{180e}'
                | '\u{200b}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

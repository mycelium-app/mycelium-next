pub(crate) fn one_line(text: &str, limit: usize) -> String {
    let visible: String = text.chars().filter_map(visible).collect();
    let words: Vec<&str> = visible.split_whitespace().collect();
    let line = words.join(" ");
    if line.chars().count() <= limit {
        return line;
    }

    let mut cut: String = line.chars().take(limit - 1).collect();
    cut.push('…');
    cut
}

pub(crate) fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn has_joiner(text: &str) -> bool {
    text.contains(['\u{200c}', '\u{200d}'])
}

fn visible(character: char) -> Option<char> {
    if character.is_whitespace() {
        return Some(' ');
    }

    let is_direction_control = matches!(
        character,
        '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{061c}'
    );
    let is_invisible = matches!(
        character,
        '\u{00ad}'
            | '\u{180e}'
            | '\u{200b}'
            | '\u{2060}'..='\u{2064}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e007f}'
    );
    let is_hidden = character.is_control() || is_direction_control || is_invisible;

    (!is_hidden).then_some(character)
}

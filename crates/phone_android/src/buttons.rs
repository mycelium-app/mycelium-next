//! Whether a notification can be answered from where it is shown.

use runtime_protocol::notifications::{Answerable, Show};

/// Android cuts a longer text.
const SHOWN_WHOLE: usize = 240;

/// The question to answer with a button. `None` also if the person might not see all of the text.
pub fn answerable(show: &Show) -> Option<&Answerable> {
    let has_line_break = show
        .text
        .contains(|letter: char| letter.is_control() || matches!(letter, '\u{2028}' | '\u{2029}'));
    let is_whole = !has_line_break && show.text.chars().count() <= SHOWN_WHOLE;

    show.question.as_ref().filter(|_| is_whole)
}

#[cfg(test)]
mod tests {
    use runtime_protocol::id::{ChatId, Mark, Position, Term};

    use super::*;

    fn has_buttons(text: &str) -> bool {
        let about = Mark {
            position: Position(1),
            term: Term::FIRST,
        };
        let show = Show {
            chat: ChatId::generate(),
            app: "chat".to_owned(),
            title: "Sourdough timings".to_owned(),
            text: text.to_owned(),
            about,
            is_question: true,
            needs_person: true,
            question: Some(Answerable {
                request: about,
                allow: "1".to_owned(),
                reject: "2".to_owned(),
            }),
            sound: true,
        };
        answerable(&show).is_some()
    }

    #[test]
    fn a_text_of_240_letters_has_buttons() {
        assert!(has_buttons(&"é".repeat(240)));
    }

    #[test]
    fn a_longer_text_has_none() {
        assert!(!has_buttons(&"é".repeat(241)));
    }

    #[test]
    fn a_text_with_a_line_break_has_none() {
        assert!(!has_buttons("Create a note?\nFeed the starter"));
        assert!(!has_buttons("Create a note?\u{2028}Feed the starter"));
    }
}

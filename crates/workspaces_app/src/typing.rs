//! What a soft keyboard types into something that takes keys and keeps no text, such as a
//! terminal. The keyboard sees the last words, so that it can also take them back.

use std::ops::Range;

use gpui_kit::*;

/// Stands before the words, so that a keyboard has something to delete when there are none.
const BEFORE: &str = " ";

/// What changed: how many characters were taken back, and what came after them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Typed {
    pub backspaces: usize,
    pub text: String,
}

pub struct Typing {
    text: String,
    marked: Option<Range<usize>>,
}

impl EventEmitter<Typed> for Typing {}

impl Default for Typing {
    fn default() -> Self {
        Self {
            text: BEFORE.to_owned(),
            marked: None,
        }
    }
}

impl Typing {
    /// Forgets the words, as after a key that is no character.
    pub fn end(&mut self) {
        *self = Self::default();
    }

    /// Ranges count as UTF-16 does. Without one it is what the keyboard has marked, or the end.
    fn replace(&mut self, range: Option<Range<usize>>, new: &str) -> (Typed, usize) {
        let length = length(&self.text);
        let range = range.or_else(|| self.marked.take());
        let range = range.unwrap_or(length..length);
        let (start, end) = (place(&self.text, range.start), place(&self.text, range.end));
        let after = format!("{}{new}{}", &self.text[..start], &self.text[end..]);
        let same = self.text.chars().zip(after.chars());
        let same = same.take_while(|(old, new)| old == new).count();
        let typed = Typed {
            backspaces: self.text.chars().skip(same).count(),
            text: after.chars().skip(same).collect(),
        };
        self.text = after;
        self.marked = None;
        if typed.text.contains('\n') || !self.text.starts_with(BEFORE) {
            self.end();
        }

        (typed, range.start)
    }

    fn take(&mut self, range: Option<Range<usize>>, new: &str, cx: &mut Context<Self>) -> usize {
        let (typed, start) = self.replace(range, new);
        if typed.backspaces > 0 || !typed.text.is_empty() {
            cx.emit(typed);
        }

        start
    }
}

fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Where the character at this UTF-16 position starts.
fn place(text: &str, at: usize) -> usize {
    let mut passed = 0;
    let found = text.char_indices().find(|(_, character)| {
        let is_there = passed >= at;
        passed += character.len_utf16();
        is_there
    });
    found.map_or(text.len(), |(place, _)| place)
}

impl EntityInputHandler for Typing {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (start, end) = (place(&self.text, range.start), place(&self.text, range.end));
        let text = self.text.get(start..end)?.to_owned();
        let from = length(&self.text[..start]);
        *adjusted = Some(from..from + length(&text));
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = length(&self.text);
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone()
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.take(range, text, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = self.take(range, new, cx);
        let end = start + length(new);
        let is_kept = !new.is_empty() && end <= length(&self.text);
        self.marked = is_kept.then_some(start..end);
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(length(&self.text))
    }
}

/// Opens the soft keyboard while the focus is here. It fills its parent, which is `relative`.
pub fn heard(typing: &Entity<Typing>, focus: &FocusHandle) -> impl IntoElement + use<> {
    let (typing, focus) = (typing.clone(), focus.clone());
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            window.handle_input(&focus, ElementInputHandler::new(bounds, typing), cx);
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod tests {
    use super::{Typed, Typing};

    fn typed(backspaces: usize, text: &str) -> Typed {
        Typed {
            backspaces,
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_word_that_the_keyboard_changes_is_typed_again_from_there() {
        let mut typing = Typing::default();
        assert_eq!(typing.replace(None, "carg").0, typed(0, "carg"));
        assert_eq!(typing.replace(Some(1..5), "cargo").0, typed(0, "o"));
        assert_eq!(typing.replace(Some(1..6), "card").0, typed(2, "d"));
        assert_eq!(typing.replace(Some(4..5), "").0, typed(1, ""));
    }

    #[test]
    fn backspace_goes_on_when_the_keyboard_knows_no_words() {
        let mut typing = Typing::default();
        for _ in 0..2 {
            assert_eq!(typing.replace(Some(0..1), "").0, typed(1, ""));
        }
    }

    #[test]
    fn places_count_as_the_keyboard_counts() {
        let mut typing = Typing::default();
        typing.replace(None, "a🦀b");
        assert_eq!(typing.replace(Some(2..4), "é").0, typed(2, "éb"));
    }

    #[test]
    fn a_new_line_starts_over() {
        let mut typing = Typing::default();
        typing.replace(None, "ls");
        assert_eq!(typing.replace(None, "\n").0, typed(0, "\n"));
        assert_eq!(typing.replace(Some(0..1), "").0, typed(1, ""));
    }
}

//! Lines of code with their numbers: a diff, or the text of a file. Only the lines
//! that show are drawn, and long ones go on below.

use std::rc::Rc;

use gpui_kit::{
    base::ObservedElement,
    component::{ActiveTheme, StyledExt, button::Button},
    prelude::FluentBuilder,
    *,
};
use ui_appearance::{code_size, palette};
use ui_chat::touch;

use crate::controls::text;
use workspaces_protocol::git::{FileDiff, Hunk, LineKind};

const LINE: Pixels = px(20.);
const TOUCHED_LINE: Pixels = px(22.);
/// Beside the numbers and the lines.
const AROUND: Pixels = px(34.);

pub struct Code {
    rows: Rc<Vec<Row>>,
    /// Enough for the highest number.
    number_width: Pixels,
    /// How many characters the longest line has.
    longest: usize,
    list: ListState,
}

enum Row {
    File(SharedString),
    Hunk(Place),
    Line {
        number: u32,
        kind: LineKind,
        text: SharedString,
    },
    Note(&'static str),
}

/// A hunk in a diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub path: SharedString,
    /// Its number in the file's diff, from 0.
    pub hunk: usize,
    /// Such as "Lines 11 to 23".
    pub lines: SharedString,
}

/// The rows of a [`Code`], in the order that they are added.
#[derive(Default)]
pub struct Rows(Vec<Row>);

impl Rows {
    pub fn file(mut self, path: &str) -> Self {
        self.0.push(Row::File(path.to_owned().into()));
        self
    }

    /// Only these hunks. None is all of them.
    pub fn hunks(mut self, diff: &FileDiff, only: &[u32], has_headings: bool) -> Self {
        for (index, hunk) in diff.hunks.iter().enumerate() {
            let is_wanted = only.iter().any(|only| usize::try_from(*only) == Ok(index));
            if !only.is_empty() && !is_wanted {
                continue;
            }

            if has_headings {
                self.0.push(Row::Hunk(Place {
                    path: diff.path.clone().into(),
                    hunk: index,
                    lines: lines_of(hunk).into(),
                }));
            }

            self.add_lines(hunk);
        }

        let note = match diff {
            FileDiff {
                is_binary: true, ..
            } => Some("This file is not text"),
            FileDiff { is_cut: true, .. } => Some("The rest is too long to show here"),
            FileDiff { hunks, .. } if hunks.is_empty() => Some("No lines changed"),
            _ => None,
        };
        self.0.extend(note.map(Row::Note));
        self
    }

    pub fn text(mut self, text: &str, is_cut: bool) -> Self {
        for (number, line) in (1..).zip(text.lines()) {
            self.add_line(number, LineKind::Same, line);
        }

        if is_cut {
            return self.note("The rest is too long to show here");
        }

        self
    }

    pub fn note(mut self, note: &'static str) -> Self {
        self.0.push(Row::Note(note));
        self
    }

    fn add_lines(&mut self, hunk: &Hunk) {
        let (mut old, mut new) = (hunk.old_start, hunk.new_start);
        for line in &hunk.lines {
            let number = match line.kind {
                LineKind::Removed => old,
                LineKind::Same | LineKind::Added => new,
            };
            self.add_line(number, line.kind, &line.text);
            if line.kind != LineKind::Added {
                old += 1;
            }

            if line.kind != LineKind::Removed {
                new += 1;
            }
        }
    }

    fn add_line(&mut self, number: u32, kind: LineKind, text: &str) {
        let text = text.trim_end_matches('\r').replace('\t', "    ").into();
        self.0.push(Row::Line { number, kind, text });
    }
}

/// The lines that a hunk leaves in the file, or the place where it took some out.
fn lines_of(hunk: &Hunk) -> String {
    let first = hunk.new_start.max(1);
    match hunk.new_lines {
        0 | 1 => format!("Line {first}"),
        count => format!("Lines {first} to {}", first + count - 1),
    }
}

impl Code {
    pub fn new(rows: Rows) -> Self {
        let highest = rows.0.iter().filter_map(|row| match row {
            Row::Line { number, .. } => Some(*number),
            _ => None,
        });
        let digits = highest.max().unwrap_or(0).max(1).ilog10() + 1;
        let number_width = px(22.).max(px(7.5) * f32::from(u16::try_from(digits).unwrap_or(10)));
        let lengths = rows.0.iter().map(|row| match row {
            Row::Line { text, .. } => text.chars().count(),
            _ => 0,
        });
        Self {
            longest: lengths.max().unwrap_or(0),
            number_width,
            list: ListState::new(rows.0.len(), ListAlignment::Top, px(400.)),
            rows: Rc::new(rows.0),
        }
    }

    /// Fills the room it gets. `button` is what can be done with a hunk. On a phone, long lines
    /// go on to the right.
    pub fn show(
        &self,
        button: impl Fn(&Place, &App) -> Option<Button> + 'static,
        cx: &App,
    ) -> AnyElement {
        let rows = self.rows.clone();
        let number_width = self.number_width;
        let lines = list(self.list.clone(), move |index, _, cx| {
            rows.get(index).map_or_else(
                || div().into_any_element(),
                |row| row.draw(index, number_width, &button, cx),
            )
        })
        .size_full();
        if !touch::is_on(cx) {
            return lines.into_any_element();
        }

        let text = cx.text_system();
        let font = text.resolve_font(&font(cx.theme().mono_font_family.clone()));
        let size = code_size(cx);
        let character = text.ch_advance(font, size).unwrap_or(size * 0.6);
        let count = f32::from(u16::try_from(self.longest).unwrap_or(u16::MAX));
        let width = number_width + AROUND + character * count;
        div()
            .id("code")
            .size_full()
            .overflow_x_scroll()
            .child(div().h_full().min_w_full().w(width.ceil()).child(lines))
            .into_any_element()
    }
}

impl Row {
    fn draw(
        &self,
        index: usize,
        number_width: Pixels,
        button: &dyn Fn(&Place, &App) -> Option<Button>,
        cx: &App,
    ) -> AnyElement {
        let colours = *palette(cx);
        let mono = |this: ObservedElement<Stateful<Div>>| {
            this.font_family(cx.theme().mono_font_family.clone())
                .text_size(code_size(cx))
        };
        let row = |label: SharedString| {
            div()
                .id(("code", index))
                .test_support()
                .w_full()
                .role(Role::Label)
                .aria_label(label)
        };
        let is_touch = touch::is_on(cx);
        let height = if is_touch { TOUCHED_LINE } else { LINE };
        match self {
            Self::Hunk(_) if is_touch && index == 0 => div().into_any_element(),
            Self::File(path) => row(path.clone())
                .flex()
                .items_center()
                .min_h(px(38.))
                .px(px(14.))
                .text_size(text(px(13.), cx))
                .child(div().min_w_0().child(path.clone()))
                .into_any_element(),
            Self::Hunk(place) => mono(row(place.lines.clone()))
                .flex()
                .items_center()
                .min_h(px(30.))
                .pl(px(14.))
                .pr(px(8.))
                .bg(colours.raised)
                .text_color(colours.muted)
                .child(div().flex_1().min_w_0().child(place.lines.clone()))
                .children(button(place, cx))
                .into_any_element(),
            Self::Line { number, kind, text } => {
                let (word, back) = match kind {
                    LineKind::Same => ("Line", None),
                    LineKind::Added => ("Added line", Some(colours.good)),
                    LineKind::Removed => ("Removed line", Some(colours.danger)),
                };
                mono(row(format!("{word} {number}: {text}").into()))
                    .flex()
                    .gap(px(10.))
                    .pl(px(10.))
                    .pr(px(14.))
                    .line_height(height)
                    .text_color(if is_touch { colours.text } else { colours.soft })
                    .when(is_touch, Styled::whitespace_nowrap)
                    .when_some(back, |this, back| this.bg(back.opacity(0.18)))
                    .child(
                        div()
                            .flex_none()
                            .w(number_width)
                            .text_right()
                            .text_color(colours.muted)
                            .child(number.to_string()),
                    )
                    .child(div().flex_1().min_w_0().min_h(height).child(text.clone()))
                    .into_any_element()
            }
            Self::Note(note) => row((*note).into())
                .px(px(14.))
                .py(px(10.))
                .text_size(text(px(13.), cx))
                .text_color(colours.muted)
                .child(*note)
                .into_any_element(),
        }
    }
}

/// How many lines a change added and removed. Nothing for a file that is not text.
pub fn counts(added: Option<u32>, removed: Option<u32>, cx: &App) -> Option<Div> {
    let colours = *palette(cx);
    let (added, removed) = (added?, removed?);
    Some(
        div()
            .h_flex()
            .flex_none()
            .gap(px(9.))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(code_size(cx))
            .child(div().text_color(colours.good).child(format!("+{added}")))
            .child(div().text_color(colours.bad).child(format!("−{removed}"))),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use workspaces_protocol::git::{FileDiff, Hunk, Line, LineKind};

    use super::{Row, Rows};

    fn line(kind: LineKind, text: &str) -> Line {
        Line {
            kind,
            text: text.to_owned(),
            ends_file: false,
        }
    }

    #[test]
    fn removed_lines_have_their_old_numbers_and_the_others_their_new_ones() {
        let hunk = Hunk {
            old_start: 12,
            old_lines: 3,
            new_start: 14,
            new_lines: 3,
            lines: vec![
                line(LineKind::Same, "fn send() {"),
                line(LineKind::Removed, "\told();"),
                line(LineKind::Added, "\tnew();"),
                line(LineKind::Same, "}"),
            ],
        };
        let diff = FileDiff {
            path: "src/send.rs".to_owned(),
            old_path: None,
            hunks: vec![hunk],
            is_cut: false,
            is_binary: false,
        };

        let rows = Rows::default().hunks(&diff, &[], true);
        let mut numbers = Vec::new();
        for row in &rows.0 {
            match row {
                Row::Hunk(place) => assert_eq!(place.lines, "Lines 14 to 16"),
                Row::Line { number, text, .. } => numbers.push((*number, text.to_string())),
                Row::File(_) | Row::Note(_) => panic!("nothing else was added"),
            }
        }

        let expected = [
            (14, "fn send() {"),
            (13, "    old();"),
            (15, "    new();"),
            (16, "}"),
        ];
        let expected = expected.map(|(number, text)| (number, text.to_owned()));
        assert_eq!(numbers, expected);
    }
}

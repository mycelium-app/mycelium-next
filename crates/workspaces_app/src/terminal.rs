//! One terminal: what its programs wrote, and what the person types into it.

use std::{cell::RefCell, mem, rc::Rc};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as Cell, Side},
    selection::{Selection, SelectionType},
    term::{
        Config, TermMode,
        cell::{self, Flags},
    },
    vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb},
};
use gpui_kit::{component::ActiveTheme, *};
use ui_appearance::{Palette, code_size, palette};
use ui_chat::touch;
use workspaces_protocol::message::Size as Room;

use crate::{
    keys,
    typing::{Typed, Typing, heard},
};

const LINE: Pixels = px(19.);
const AROUND: Point<Pixels> = point(px(16.), px(6.));
const FIRST_ROOM: Room = Room {
    rows: 24,
    columns: 80,
};

actions!(terminal, [Leave, Copy, Paste, PageUp, PageDown]);

/// Call it after the keys of the window were bound: of two that are equally close, the
/// later one wins.
pub fn init(cx: &mut App) {
    let context = Some("Terminal");
    cx.bind_keys([
        KeyBinding::new("tab", NoAction, context),
        KeyBinding::new("shift-tab", NoAction, context),
        KeyBinding::new("ctrl-n", NoAction, context),
        KeyBinding::new("ctrl-b", NoAction, context),
        KeyBinding::new("ctrl-shift-tab", Leave, context),
        KeyBinding::new("ctrl-shift-c", Copy, context),
        KeyBinding::new("ctrl-shift-v", Paste, context),
        KeyBinding::new("shift-insert", Paste, context),
        KeyBinding::new("shift-pageup", PageUp, context),
        KeyBinding::new("shift-pagedown", PageDown, context),
    ]);
}

/// What goes to the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sent {
    Typed(Vec<u8>),
    Resized(Room),
}

pub struct Terminal {
    name: SharedString,
    term: Term<Answers>,
    parser: Processor,
    answers: Answers,
    room: Room,
    /// Where it was drawn last, and how large one character is.
    place: Bounds<Pixels>,
    character: Pixels,
    /// Less than a line of scrolling.
    scrolled: Pixels,
    focus: FocusHandle,
    typing: Entity<Typing>,
    /// Held until the next key, for a keyboard that has no such keys.
    held: Modifiers,
}

impl EventEmitter<Sent> for Terminal {}

/// What a program asked the terminal, and gets an answer to.
#[derive(Clone, Default)]
struct Answers(Rc<RefCell<Vec<u8>>>);

impl EventListener for Answers {
    fn send_event(&self, event: Event) {
        if let Event::PtyWrite(answer) = event {
            self.0.borrow_mut().extend(answer.into_bytes());
        }
    }
}

struct Grid(Room);

impl Dimensions for Grid {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.0.rows.into()
    }

    fn columns(&self) -> usize {
        self.0.columns.into()
    }
}

/// How a stretch of characters looks.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    colour: Hsla,
    back: Option<Hsla>,
    is_bold: bool,
    is_italic: bool,
    is_underlined: bool,
    is_struck: bool,
}

/// A line of the screen, as text and the looks in it.
#[derive(Default)]
struct Row {
    text: String,
    looks: Vec<(usize, Look)>,
}

impl Terminal {
    pub fn new(name: impl Into<SharedString>, cx: &mut Context<Self>) -> Self {
        let answers = Answers::default();
        let typing = cx.new(|_| Typing::default());
        cx.subscribe(&typing, |this, _, typed: &Typed, cx| this.take(typed, cx))
            .detach();
        Self {
            name: name.into(),
            term: Term::new(Config::default(), &Grid(FIRST_ROOM), answers.clone()),
            parser: Processor::new(),
            answers,
            room: FIRST_ROOM,
            place: Bounds::default(),
            character: px(8.),
            scrolled: px(0.),
            focus: cx.focus_handle(),
            typing,
            held: Modifiers::default(),
        }
    }

    pub fn room(&self) -> Room {
        self.room
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }

    /// Shows what the programs wrote.
    pub fn write(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.parser.advance(&mut self.term, bytes);
        let answer = mem::take(&mut *self.answers.0.borrow_mut());
        if !answer.is_empty() {
            cx.emit(Sent::Typed(answer));
        }

        cx.notify();
    }

    fn type_in(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        self.term.selection = None;
        self.term.scroll_display(Scroll::Bottom);
        cx.emit(Sent::Typed(bytes));
        cx.notify();
    }

    fn press(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.press_key(event.keystroke.clone(), cx) {
            self.typing.update(cx, |typing, _| typing.end());
            cx.stop_propagation();
        }
    }

    /// Says whether it types anything.
    fn press_key(&mut self, mut key: Keystroke, cx: &mut Context<Self>) -> bool {
        key.modifiers |= self.held;
        let Some(bytes) = keys::bytes(&key, *self.term.mode()) else {
            return false;
        };

        self.held = Modifiers::default();
        self.type_in(bytes, cx);
        true
    }

    /// Presses a key that a soft keyboard does not have.
    pub fn press_named(&mut self, name: &str, cx: &mut Context<Self>) {
        self.press_key(named(name), cx);
        self.typing.update(cx, |typing, _| typing.end());
    }

    pub fn held(&self) -> Modifiers {
        self.held
    }

    /// Changes what goes with the next key.
    pub fn hold(&mut self, held: Modifiers, cx: &mut Context<Self>) {
        self.held = held;
        cx.notify();
    }

    fn take(&mut self, typed: &Typed, cx: &mut Context<Self>) {
        for _ in 0..typed.backspaces {
            self.press_key(named("backspace"), cx);
        }

        for character in typed.text.chars() {
            let key = match character {
                '\n' => named("enter"),
                ' ' => named("space"),
                _ => Keystroke {
                    key_char: Some(character.to_string()),
                    ..named(&character.to_lowercase().to_string())
                },
            };
            self.press_key(key, cx);
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let selected = self.term.selection_to_string();
        if let Some(text) = selected.filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if let Some(text) = text {
            self.type_in(keys::pasted(&text, *self.term.mode()), cx);
        }
    }

    /// Takes as many lines and columns as fit.
    fn fit(&mut self, place: Bounds<Pixels>, character: Pixels, cx: &mut Context<Self>) {
        self.place = place;
        self.character = character;
        let count = |space: Pixels, one: Pixels| {
            let count = (space / one).floor().clamp(2., 1_000.);
            count as u16
        };
        let room = Room {
            rows: count(place.size.height - AROUND.y * 2., LINE),
            columns: count(place.size.width - AROUND.x * 2., character),
        };
        if room != self.room {
            self.room = room;
            self.term.resize(Grid(room));
            cx.emit(Sent::Resized(room));
            cx.notify();
        }
    }

    /// The character at a place in the window, and the half of it.
    fn cell_at(&self, position: Point<Pixels>) -> (Cell, Side) {
        let inside = position - self.place.origin - AROUND;
        let column = (inside.x / self.character).max(0.);
        let line = (inside.y / LINE).max(0.);
        let side = if column.fract() < 0.5 {
            Side::Left
        } else {
            Side::Right
        };
        let column = (column as usize).min(usize::from(self.room.columns) - 1);
        let line = (line as i32).min(i32::from(self.room.rows) - 1);
        let offset = i32::try_from(self.term.grid().display_offset()).unwrap_or_default();
        (Cell::new(Line(line - offset), Column(column)), side)
    }

    fn start_selection(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let (cell, side) = self.cell_at(event.position);
        let kind = match event.click_count {
            1 => SelectionType::Simple,
            2 => SelectionType::Semantic,
            _ => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(kind, cell, side));
        cx.notify();
    }

    fn extend_selection(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !event.dragging() {
            return;
        }

        let (cell, side) = self.cell_at(event.position);
        if let Some(selection) = &mut self.term.selection {
            selection.update(cell, side);
            cx.notify();
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let distance = match event.delta {
            ScrollDelta::Pixels(distance) => distance.y,
            ScrollDelta::Lines(lines) => LINE * lines.y,
        };
        self.scrolled += distance;
        let lines = (self.scrolled / LINE).trunc();
        self.scrolled -= LINE * lines;
        let lines = lines as i32;
        if lines == 0 {
            return;
        }

        let full_screen = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
        if self.term.mode().contains(full_screen) {
            let key = if lines > 0 { "\x1bOA" } else { "\x1bOB" };
            let count = usize::try_from(lines.unsigned_abs()).unwrap_or_default();
            cx.emit(Sent::Typed(key.repeat(count).into_bytes()));
        } else {
            self.term.scroll_display(Scroll::Delta(lines));
        }

        cx.stop_propagation();
        cx.notify();
    }

    fn turn_page(&mut self, page: Scroll, cx: &mut Context<Self>) {
        self.term.scroll_display(page);
        cx.notify();
    }

    fn rows(&self, has_focus: bool, colours: &Palette) -> Vec<Row> {
        let content = self.term.renderable_content();
        let offset = i32::try_from(content.display_offset).unwrap_or_default();
        let mut rows = Vec::new();
        rows.resize_with(self.room.rows.into(), Row::default);
        for shown in content.display_iter {
            let line = usize::try_from(shown.point.line.0 + offset);
            let Some(row) = line.ok().and_then(|line| rows.get_mut(line)) else {
                continue;
            };
            if shown.cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }

            let mut look = look(shown.cell, colours);
            let selection = content.selection.as_ref();
            if selection.is_some_and(|selection| selection.contains(shown.point)) {
                look.back = Some(colours.selected);
            }

            let is_cursor =
                content.cursor.shape != CursorShape::Hidden && content.cursor.point == shown.point;
            if is_cursor && has_focus {
                look.back = Some(colours.text);
                look.colour = colours.side;
            } else if is_cursor {
                look.back = Some(colours.control);
            }

            row.push(shown.cell, look);
        }

        rows
    }
}

impl Row {
    fn push(&mut self, cell: &cell::Cell, look: Look) {
        let before = self.text.len();
        let is_drawn = !cell.flags.contains(Flags::HIDDEN) && !cell.c.is_control();
        self.text.push(if is_drawn { cell.c } else { ' ' });
        self.text.extend(cell.zerowidth().into_iter().flatten());
        let length = self.text.len() - before;
        match self.looks.last_mut() {
            Some((known, last)) if *last == look => *known += length,
            _ => self.looks.push((length, look)),
        }
    }

    fn draw(self, index: usize, font: &Font) -> AnyElement {
        let said = self.text.trim_end().to_owned();
        let runs = self.looks.into_iter().map(|(len, look)| {
            let font = if look.is_bold {
                font.clone().bold()
            } else {
                font.clone()
            };
            TextRun {
                len,
                font: if look.is_italic { font.italic() } else { font },
                color: look.colour,
                background_color: look.back,
                underline: look.is_underlined.then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(look.colour),
                    wavy: false,
                }),
                strikethrough: look.is_struck.then(|| StrikethroughStyle {
                    thickness: px(1.),
                    color: Some(look.colour),
                }),
            }
        });
        let text = StyledText::new(self.text).with_runs(runs.collect());
        let line = div()
            .id(("terminal-line", index))
            .h(LINE)
            .whitespace_nowrap()
            .child(text);
        if said.is_empty() {
            return line.into_any_element();
        }

        line.test_support()
            .role(Role::Label)
            .aria_label(said)
            .into_any_element()
    }
}

fn named(key: &str) -> Keystroke {
    Keystroke {
        key: key.to_owned(),
        ..Keystroke::default()
    }
}

fn look(cell: &cell::Cell, colours: &Palette) -> Look {
    let flags = cell.flags;
    let is_plain = cell.bg == Color::Named(NamedColor::Background);
    let mut colour = colour_of(cell.fg, colours);
    let mut back = (!is_plain).then(|| colour_of(cell.bg, colours));
    if flags.contains(Flags::INVERSE) {
        let text = back.unwrap_or(colours.side);
        back = Some(colour);
        colour = text;
    }

    if flags.contains(Flags::DIM) {
        colour = colour.opacity(0.7);
    }

    Look {
        colour,
        back,
        is_bold: flags.contains(Flags::BOLD),
        is_italic: flags.contains(Flags::ITALIC),
        is_underlined: flags.intersects(Flags::ALL_UNDERLINES),
        is_struck: flags.contains(Flags::STRIKEOUT),
    }
}

fn colour_of(colour: Color, colours: &Palette) -> Hsla {
    match colour {
        Color::Spec(Rgb { r, g, b }) => of_rgb(r, g, b),
        Color::Indexed(index @ 0..=15) => of_sixteen(index, colours),
        Color::Indexed(index @ 16..=231) => {
            let step = |part: u8| if part == 0 { 0 } else { 55 + 40 * part };
            let index = index - 16;
            of_rgb(step(index / 36), step(index / 6 % 6), step(index % 6))
        }
        Color::Indexed(index) => {
            let grey = 8 + 10 * (index - 232);
            of_rgb(grey, grey, grey)
        }
        Color::Named(name) => match name {
            NamedColor::Background => colours.side,
            NamedColor::Black | NamedColor::DimBlack => of_sixteen(0, colours),
            NamedColor::Red | NamedColor::DimRed => of_sixteen(1, colours),
            NamedColor::Green | NamedColor::DimGreen => of_sixteen(2, colours),
            NamedColor::Yellow | NamedColor::DimYellow => of_sixteen(3, colours),
            NamedColor::Blue | NamedColor::DimBlue => of_sixteen(4, colours),
            NamedColor::Magenta | NamedColor::DimMagenta => of_sixteen(5, colours),
            NamedColor::Cyan | NamedColor::DimCyan => of_sixteen(6, colours),
            NamedColor::White | NamedColor::DimWhite => of_sixteen(7, colours),
            NamedColor::BrightBlack => of_sixteen(8, colours),
            NamedColor::BrightRed => of_sixteen(9, colours),
            NamedColor::BrightGreen => of_sixteen(10, colours),
            NamedColor::BrightYellow => of_sixteen(11, colours),
            NamedColor::BrightBlue => of_sixteen(12, colours),
            NamedColor::BrightMagenta => of_sixteen(13, colours),
            NamedColor::BrightCyan => of_sixteen(14, colours),
            NamedColor::BrightWhite => of_sixteen(15, colours),
            _ => colours.soft,
        },
    }
}

fn of_rgb(r: u8, g: u8, b: u8) -> Hsla {
    rgb(u32::from_be_bytes([0, r, g, b])).into()
}

/// The 16 colours that a terminal lets its look choose.
fn of_sixteen(index: u8, colours: &Palette) -> Hsla {
    match index {
        0 => colours.control,
        8 => colours.muted,
        1 | 9 => colours.bad,
        2 | 10 => colours.good,
        3 | 11 => colours.warning,
        4 | 12 => colours.accent,
        5 | 13 => colours.syntax.keyword,
        6 | 14 => colours.syntax.kind,
        7 => colours.soft,
        _ => colours.text,
    }
}

impl Render for Terminal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let font = font(cx.theme().mono_font_family.clone());
        let size = code_size(cx);
        let rows = self.rows(self.focus.is_focused(window), &colours);
        let rows = rows.into_iter().enumerate();
        let rows: Vec<_> = rows.map(|(index, row)| row.draw(index, &font)).collect();
        let this = cx.weak_entity();
        let measure = canvas(
            move |bounds, window, cx| {
                let text = window.text_system();
                let character = text.ch_advance(text.resolve_font(&font), size);
                let character = character.unwrap_or(size * 0.6).max(px(1.));
                let _ = this.update(cx, |this, cx| this.fit(bounds, character, cx));
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        div()
            .id("terminal")
            .test_support()
            .role(Role::Terminal)
            .aria_label(format!("{}. Ctrl+Shift+Tab leaves it", self.name))
            .key_context("Terminal")
            .track_focus(&self.focus)
            .tab_index(0)
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor_text()
            .px(AROUND.x)
            .py(AROUND.y)
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(size)
            .line_height(LINE)
            .text_color(colours.soft)
            .on_action(cx.listener(|_, _: &Leave, window, cx| window.focus_prev(cx)))
            .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.turn_page(Scroll::PageUp, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                this.turn_page(Scroll::PageDown, cx);
            }))
            .on_key_down(cx.listener(|this, event, _, cx| this.press(event, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event, window, cx| {
                    this.focus(window, cx);
                    this.start_selection(event, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event, _, cx| this.extend_selection(event, cx)))
            .on_scroll(cx.listener(|this, event, _, cx| this.scroll(event, cx)))
            .child(measure)
            .children(touch::is_on(cx).then(|| heard(&self.typing, &self.focus)))
            .children(rows)
    }
}

//! What a person fills in, with its label and what is wrong with it.

use gpui_kit::{
    AnyElement, App, Div, ElementId, Entity, Focusable, InteractiveElement, IntoElement,
    ParentElement, Pixels, RenderOnce, Role, SharedString, Stateful, StatefulInteractiveElement,
    Styled, TestSupportExt, Window,
    base::ObservedElement,
    component::{
        ActiveTheme, Icon, StyledExt,
        input::{Input, InputState, Textarea, TextareaState},
    },
    div,
    prelude::FluentBuilder,
    px,
};

use crate::{
    controls::line_inside,
    theme::{palette, row, text},
};

const LINES: Pixels = px(84.);

/// A control under its label.
pub fn field(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    div()
        .v_flex()
        .min_w_0()
        .gap(px(5.))
        .child(
            div()
                .text_size(text(px(13.), cx))
                .line_height(text(px(18.), cx))
                .text_color(palette(cx).muted)
                .child(label.into()),
        )
        .child(control)
}

/// A field to type in, with what is wrong under it.
pub fn text_field(
    label: impl Into<SharedString>,
    input: &Entity<InputState>,
    error: Option<&SharedString>,
    cx: &App,
) -> Div {
    let label = label.into();
    let control = TextBox::new(label.clone(), input).wrong(error.is_some());
    let error = error.map(|error| problem(label.clone(), error.clone(), cx));
    field(label, control, cx).children(error)
}

/// What went wrong and how to fix it.
pub fn problem(
    id: impl Into<SharedString>,
    said: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let said = said.into();
    let line = text(px(18.), cx);
    let picture = Icon::default().data(include_bytes!("../icons/problem.svg"));
    div()
        .id(ElementId::Name(format!("problem-{}", id.into()).into()))
        .test_support()
        .role(Role::Alert)
        .aria_label(said.clone())
        .h_flex()
        .items_start()
        .gap(px(6.))
        .text_size(text(px(13.), cx))
        .line_height(line)
        .text_color(palette(cx).bad)
        .child(
            div()
                .h_flex()
                .flex_none()
                .h(line)
                .child(picture.size(text(px(16.), cx))),
        )
        .child(div().min_w_0().child(said))
}

/// Gives what is typed in an edge, and a line while the typing goes there.
pub fn typing_edge<T: Styled>(content: T, is_typing: bool, is_wrong: bool, cx: &App) -> T {
    let colours = *palette(cx);
    let edge = match (is_typing, is_wrong) {
        (true, _) => colours.accent,
        (false, true) => colours.bad,
        (false, false) => colours.control,
    };
    let mut content = content.border_1().border_color(edge);
    if is_typing {
        content.style().box_shadow = Some(line_inside(cx));
    }

    content
}

enum Typed {
    Line(Entity<InputState>),
    Lines(Entity<TextareaState>, Pixels),
}

/// A box to type in. Its children stand behind the text.
#[derive(IntoElement)]
pub struct TextBox {
    label: SharedString,
    typed: Typed,
    is_wrong: bool,
    is_code: bool,
    behind: Vec<AnyElement>,
}

impl TextBox {
    pub fn new(label: impl Into<SharedString>, input: &Entity<InputState>) -> Self {
        Self::of(label, Typed::Line(input.clone()))
    }

    pub fn of_lines(label: impl Into<SharedString>, input: &Entity<TextareaState>) -> Self {
        Self::of(label, Typed::Lines(input.clone(), LINES))
    }

    fn of(label: impl Into<SharedString>, typed: Typed) -> Self {
        Self {
            label: label.into(),
            typed,
            is_wrong: false,
            is_code: false,
            behind: Vec::new(),
        }
    }

    /// The height of a box of several lines, if a form needs more than usual.
    pub fn height(mut self, new: Pixels) -> Self {
        if let Typed::Lines(_, height) = &mut self.typed {
            *height = new;
        }

        self
    }

    pub fn wrong(mut self, is_wrong: bool) -> Self {
        self.is_wrong = is_wrong;
        self
    }

    /// Shows what is typed in the font of code.
    pub fn code(mut self) -> Self {
        self.is_code = true;
        self
    }
}

impl ParentElement for TextBox {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.behind.extend(elements);
    }
}

impl RenderOnce for TextBox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let size = text(px(14.), cx);
        let font = cx.theme().mono_font_family.clone();
        let (focus, height, typed) = match self.typed {
            Typed::Line(input) => (
                input.focus_handle(cx),
                row(px(34.), cx),
                Input::new(&input)
                    .appearance(false)
                    .aria_label(self.label)
                    .h_full()
                    .text_size(size)
                    .when(self.is_code, |input| input.font_family(font))
                    .into_any_element(),
            ),
            Typed::Lines(input, height) => (
                input.focus_handle(cx),
                row(height, cx),
                Textarea::new(&input)
                    .appearance(false)
                    .aria_label(self.label)
                    .h_full()
                    .text_size(size)
                    .when(self.is_code, |input| input.font_family(font))
                    .into_any_element(),
            ),
        };
        let content = div()
            .flex()
            .items_center()
            .w_full()
            .h(height)
            .rounded(px(8.))
            .bg(palette(cx).raised)
            .child(div().flex_1().min_w_0().h_full().child(typed))
            .children(self.behind);
        typing_edge(content, focus.is_focused(window), self.is_wrong, cx)
    }
}

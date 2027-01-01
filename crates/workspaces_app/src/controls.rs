//! The controls of every app, which on a phone are large enough for a finger.

use gpui_kit::{
    base::ObservedElement,
    component::{
        Icon, StyledExt,
        button::Button,
        input::{Input, InputState, Textarea, TextareaState},
    },
    prelude::FluentBuilder,
    *,
};
use ui_appearance::{self as desktop, field, filled_button, palette, problem};
use ui_chat::touch::{self, PRESSED};

use crate::{
    icons::{self, icon},
    menu::{Menu, MenuButton},
};

const RADIUS: Pixels = px(12.);
/// What text on a phone has more than the same text on a desktop.
const LARGER: Pixels = px(2.);

pub fn text(size: Pixels, cx: &App) -> Pixels {
    let larger = if touch::is_on(cx) { LARGER } else { px(0.) };
    desktop::text(size + larger, cx)
}

pub fn row(height: Pixels, cx: &App) -> Pixels {
    let height = desktop::row(height, cx);
    if touch::is_on(cx) {
        height.max(PRESSED)
    } else {
        height
    }
}

/// A button with words, in the form of a phone.
fn pressed(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    [colour, hover, front]: [Hsla; 3],
    cx: &App,
) -> Button {
    let label = label.into();
    let words = div()
        .min_w_0()
        .truncate()
        .text_size(text(px(14.), cx))
        .child(label.clone());
    filled_button(id, colour, hover, front, cx)
        .h(PRESSED)
        .px(px(16.))
        .rounded(RADIUS)
        .font_semibold()
        .accessibility_label(label)
        .child(words)
}

pub fn main_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    if !touch::is_on(cx) {
        return desktop::main_button(id, label, cx);
    }

    let colours = palette(cx);
    let look = [colours.accent, colours.accent_hover, colours.on_accent];
    pressed(id, label, look, cx)
}

pub fn quiet_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    if !touch::is_on(cx) {
        return desktop::quiet_button(id, label, cx);
    }

    let colours = palette(cx);
    let (colour, hover) = (colours.dialog_button, colours.dialog_button_hover);
    pressed(id, label, [colour, hover, colours.text], cx)
}

pub fn delete_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    if !touch::is_on(cx) {
        return desktop::delete_button(id, label, cx);
    }

    let colours = palette(cx);
    let look = [colours.danger, colours.danger_hover, colours.on_danger];
    pressed(id, label, look, cx)
}

pub fn icon_button(
    id: impl Into<ElementId>,
    picture: &[u8],
    label: impl Into<SharedString>,
    cx: &App,
) -> Button {
    if touch::is_on(cx) {
        touch::round_button(id, picture, label)
    } else {
        desktop::icon_button(id, picture, label, cx)
    }
}

pub fn list_entry(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_shown: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    desktop::list_entry(id, label, is_shown, cx).when(touch::is_on(cx), |entry| {
        entry.min_h(PRESSED).rounded(RADIUS)
    })
}

pub fn select(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    picture: Option<Icon>,
    value: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let select = desktop::select(id, label, picture, value, cx);
    select.when(touch::is_on(cx), |select| {
        select.min_h(PRESSED).rounded(RADIUS).border_0()
    })
}

enum Typed {
    Line(Entity<InputState>),
    Lines(Entity<TextareaState>, Pixels),
}

/// A box to type in, which on a phone has a surface and no edge.
#[derive(IntoElement)]
pub struct TextBox {
    label: SharedString,
    typed: Typed,
    is_wrong: bool,
}

impl TextBox {
    pub fn new(label: impl Into<SharedString>, input: &Entity<InputState>) -> Self {
        Self {
            label: label.into(),
            typed: Typed::Line(input.clone()),
            is_wrong: false,
        }
    }

    pub fn of_lines(
        label: impl Into<SharedString>,
        input: &Entity<TextareaState>,
        height: Pixels,
    ) -> Self {
        Self {
            label: label.into(),
            typed: Typed::Lines(input.clone(), height),
            is_wrong: false,
        }
    }
}

impl RenderOnce for TextBox {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        if !touch::is_on(cx) {
            let same = match &self.typed {
                Typed::Line(input) => desktop::TextBox::new(self.label, input),
                Typed::Lines(input, height) => {
                    desktop::TextBox::of_lines(self.label, input).height(*height)
                }
            };
            return same.wrong(self.is_wrong).into_any_element();
        }

        let size = text(px(14.), cx);
        let (focus, height, typed) = match &self.typed {
            Typed::Line(input) => {
                let focus = input.focus_handle(cx);
                let input = Input::new(input).appearance(false).aria_label(self.label);
                (focus, PRESSED, input.text_size(size).into_any_element())
            }
            Typed::Lines(input, height) => {
                let focus = input.focus_handle(cx);
                let input = Textarea::new(input)
                    .appearance(false)
                    .aria_label(self.label);
                (
                    focus,
                    *height,
                    input.h_full().text_size(size).into_any_element(),
                )
            }
        };
        div()
            .id(&focus)
            .on_click(move |_, window, cx| focus.focus(window, cx))
            .h_flex()
            .w_full()
            .h(height)
            .rounded(RADIUS)
            .bg(palette(cx).raised)
            .child(typed)
            .into_any_element()
    }
}

/// A box to type in under its label, with what is wrong under it.
pub fn text_field(
    label: impl Into<SharedString>,
    input: &Entity<InputState>,
    error: Option<&SharedString>,
    cx: &App,
) -> Div {
    let label = label.into();
    let mut typed = TextBox::new(label.clone(), input);
    typed.is_wrong = error.is_some();
    let error = error.map(|error| problem(label.clone(), error.clone(), cx));
    field(label, typed, cx).children(error)
}

/// A button, and joined to it one with the same colours and a menu of what else can be
/// done, which `label` names.
pub fn split_button(
    button: Button,
    look: [Hsla; 3],
    (id, label): (&'static str, &'static str),
    menu: impl Fn(Menu, &App) -> Menu + 'static,
    cx: &App,
) -> Div {
    let [colour, hover, front] = look;
    let is_touch = touch::is_on(cx);
    let more = filled_button(id, colour, hover, front, cx)
        .h(row(px(32.), cx))
        .px(px(8.))
        .when(is_touch, |more| more.w(PRESSED).rounded(RADIUS))
        .rounded_l(px(0.))
        .accessibility_label(label)
        .tooltip(label)
        .child(icon(icons::DOWN).size(text(px(14.), cx)).flex_none());
    div()
        .h_flex()
        .flex_none()
        .gap(px(if is_touch { 2. } else { 1. }))
        .child(button.rounded_r(px(0.)))
        .child(MenuButton::new(more, label, Anchor::TopRight, menu))
}

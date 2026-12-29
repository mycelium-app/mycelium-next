use gpui_kit::{
    AnyElement, App, Axis, Hsla, InteractiveElement, IntoElement, ParentElement, RenderOnce, Role,
    SharedString, StatefulInteractiveElement, Styled, Window,
    base::{Radio, RadioGroup},
    div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder,
    px,
};

use crate::{
    choice::{
        Accent, Appearance, ChatWidth, CodeSize, Density, ReduceMotion, TextSize, Theme, Times,
    },
    palette::Palette,
    theme::{appearance, change, desktop_accent, palette, row, text, unsaved},
};

/// Every option, one row each. A choice applies at once.
#[derive(IntoElement)]
pub struct AppearanceForm {
    in_dialog: bool,
}

impl AppearanceForm {
    pub fn on_page() -> Self {
        Self { in_dialog: false }
    }

    pub fn in_dialog() -> Self {
        Self { in_dialog: true }
    }
}

impl RenderOnce for AppearanceForm {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let chosen = appearance(cx);
        let colours = *palette(cx);
        let track = if self.in_dialog {
            colours.dialog_track
        } else {
            colours.raised
        };
        let rows = [
            (
                "Theme",
                segments(
                    "Theme",
                    track,
                    Theme::ALL,
                    chosen.theme,
                    Theme::label,
                    |all, new| {
                        all.theme = new;
                    },
                    cx,
                ),
            ),
            ("Accent", accents(chosen.accent, cx)),
            (
                "Text size",
                segments(
                    "Text size",
                    track,
                    TextSize::ALL,
                    chosen.text_size,
                    TextSize::label,
                    |all, new| {
                        all.text_size = new;
                    },
                    cx,
                ),
            ),
            (
                "Density",
                segments(
                    "Density",
                    track,
                    Density::ALL,
                    chosen.density,
                    Density::label,
                    |all, new| {
                        all.density = new;
                    },
                    cx,
                ),
            ),
            (
                "Chat width",
                segments(
                    "Chat width",
                    track,
                    ChatWidth::ALL,
                    chosen.chat_width,
                    ChatWidth::label,
                    |all, new| {
                        all.chat_width = new;
                    },
                    cx,
                ),
            ),
            (
                "Code size",
                segments(
                    "Code size",
                    track,
                    CodeSize::ALL,
                    chosen.code_size,
                    CodeSize::label,
                    |all, new| {
                        all.code_size = new;
                    },
                    cx,
                ),
            ),
            (
                "Reduce motion",
                segments(
                    "Reduce motion",
                    track,
                    ReduceMotion::ALL,
                    chosen.reduce_motion,
                    ReduceMotion::label,
                    |all, new| {
                        all.reduce_motion = new;
                    },
                    cx,
                ),
            ),
            (
                "Times",
                segments(
                    "Times",
                    track,
                    Times::ALL,
                    chosen.times,
                    Times::label,
                    |all, new| {
                        all.times = new;
                    },
                    cx,
                ),
            ),
        ];
        let problem = unsaved(cx).map(|reason| {
            let problem = SharedString::from(format!(
                "Your last choice could not be saved, and ends when you close this app: {reason}"
            ));
            div()
                .id("unsaved")
                .role(Role::Alert)
                .aria_label(problem.clone())
                .py_2()
                .text_color(colours.bad)
                .child(problem)
        });
        let height = row(px(50.), cx);
        div()
            .flex()
            .flex_col()
            .w_full()
            .text_color(colours.text)
            .children(problem)
            .children(
                rows.into_iter()
                    .enumerate()
                    .map(|(place, (name, choices))| {
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_x_6()
                            .gap_y_1()
                            .py_2()
                            .min_h(height)
                            .when(place > 0, |row| row.border_t_1().border_color(colours.line))
                            .child(name)
                            .child(choices)
                    }),
            )
    }
}

fn segments<T: Copy + PartialEq + 'static>(
    name: &'static str,
    track: Hsla,
    all: &[T],
    chosen: T,
    label: fn(T) -> &'static str,
    choose: fn(&mut Appearance, T),
    cx: &App,
) -> AnyElement {
    let colours = *palette(cx);
    let choices = all.iter().map(|&value| {
        let checked = value == chosen;
        radio(name, label(value), checked, &colours, move |all| {
            choose(all, value)
        })
        .h(row(px(28.), cx))
        .px(px(12.))
        .rounded(px(6.))
        .when(!checked, |radio| {
            radio
                .text_color(colours.muted)
                .hover(|style| style.text_color(colours.text))
        })
        .child(label(value))
    });
    group(name)
        .bg(track)
        .rounded(px(8.))
        .p(px(2.))
        .children(choices)
        .into_any_element()
}

fn accents(chosen: Accent, cx: &App) -> AnyElement {
    let colours = *palette(cx);
    let desktop = desktop_accent(cx);
    let choices = Accent::ALL.iter().map(|&accent| {
        let checked = accent == chosen;
        let colour = Palette::new(colours.dark, accent, desktop).accent;
        let dot = div().size(text(px(16.), cx)).rounded_full().flex_none();
        let dot = if accent == Accent::System {
            dot.bg(linear_gradient(
                135.,
                linear_color_stop(colour, 0.5),
                linear_color_stop(colours.control, 0.5),
            ))
        } else {
            dot.bg(colour)
        };
        radio("Accent", accent.label(), checked, &colours, move |all| {
            all.accent = accent
        })
        .h(row(px(32.), cx))
        .gap_2()
        .px(px(9.))
        .rounded(px(7.))
        .when(!checked, |radio| {
            radio.hover(|style| style.bg(colours.hover))
        })
        .child(dot)
        .child(accent.label())
    });
    group("Accent").gap_1().children(choices).into_any_element()
}

fn group(name: &'static str) -> RadioGroup {
    RadioGroup::new(name)
        .axis(Axis::Horizontal)
        .aria_label(name)
        .flex()
        .flex_wrap()
}

fn radio(
    option: &str,
    label: &'static str,
    checked: bool,
    colours: &Palette,
    choose: impl Fn(&mut Appearance) + 'static,
) -> Radio {
    let accent = colours.accent;
    Radio::new(SharedString::from(format!("{option}: {label}")))
        .checked(checked)
        .accessibility_label(label)
        .on_change(move |_, _, _, cx| change(cx, |all| choose(all)))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .cursor_pointer()
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .focus_visible(|style| style.border_color(accent))
        .when(checked, |radio| {
            radio
                .bg(colours.selected)
                .text_color(colours.text)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        })
}

//! The sidebar of an app: its name, what it lists, and what stays at the bottom.

use gpui_kit::{
    base::ObservedElement,
    component::{Icon, StyledExt, TitleBar, button::Button},
    prelude::FluentBuilder,
    *,
};

use crate::{list_entry, palette, row, text};

pub const WIDTH: Pixels = px(300.);
const NAME_ROW: Pixels = px(54.);

/// What holds the parts. `is_alone` is set while it takes the whole window.
pub fn frame(
    name: impl Into<SharedString>,
    is_alone: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    div()
        .id("sidebar")
        .test_support()
        .role(Role::Navigation)
        .aria_label(name.into())
        .v_flex()
        .h_full()
        .bg(palette(cx).side)
        .map(|this| {
            if is_alone {
                this.w_full()
            } else {
                this.w(WIDTH).flex_none()
            }
        })
}

/// The name of the app and its buttons, to move the window by.
pub fn name_row(
    picture: Icon,
    name: impl Into<SharedString>,
    buttons: impl IntoIterator<Item = AnyElement>,
    is_alone: bool,
    cx: &App,
) -> TitleBar {
    let picture = picture.size(px(22.)).text_color(palette(cx).accent);
    top_row(px(16.), is_alone, cx).child(
        div()
            .h_flex()
            .w_full()
            .gap(px(9.))
            .child(picture)
            .child(heading(name, cx))
            .children(buttons),
    )
}

/// The name of a list that stands in for the usual one, behind the way back.
pub fn back_row(back: Button, name: impl Into<SharedString>, is_alone: bool, cx: &App) -> TitleBar {
    top_row(px(8.), is_alone, cx).child(
        div()
            .h_flex()
            .w_full()
            .gap(px(4.))
            .child(back)
            .child(heading(name, cx)),
    )
}

fn top_row(left: Pixels, is_alone: bool, cx: &App) -> TitleBar {
    TitleBar::new()
        .window_controls(is_alone)
        .h(NAME_ROW)
        .pl(left)
        .pr_2()
        .border_b_0()
        .bg(palette(cx).side)
}

fn heading(name: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .flex_1()
        .text_size(text(px(15.), cx))
        .font_semibold()
        .child(name.into())
}

/// The part that scrolls.
pub fn list() -> Stateful<Div> {
    div()
        .id("list")
        .v_flex()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px_2()
        .pb_2()
}

/// The part that always shows, at the bottom.
pub fn foot() -> Div {
    div().v_flex().flex_none().p_2()
}

/// An entry with a picture, such as for a page.
pub fn link(
    id: impl Into<ElementId>,
    picture: Icon,
    name: impl Into<SharedString>,
    is_open: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let name = name.into();
    list_entry(id, name.clone(), is_open, cx)
        .h(row(px(32.), cx))
        .gap(px(9.))
        .child(
            div()
                .flex()
                .flex_none()
                .w(px(22.))
                .justify_center()
                .child(picture.size(px(17.))),
        )
        .child(div().flex_1().min_w_0().truncate().child(name))
}

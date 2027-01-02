//! The parts that several pages draw.

use gpui_kit::{
    base::ObservedElement,
    component::{
        Icon, StyledExt, TitleBar,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{id::GroupId, settings::Group};
use ui_appearance::{filled_button, group_symbol, no_group_symbol, palette};
use ui_chat::touch;

use crate::{
    controls::{row, text},
    icons::{self, icon},
    listing::Stage,
    menu::Choice,
};

pub const PAGE_WIDTH: Pixels = px(760.);
/// What a finger presses in a row of parts that share the width.
pub const SEGMENT: Pixels = px(44.);

/// The bar at the top of a page or a panel. Its content never gets wider than the bar.
pub fn title_bar(content: impl IntoElement, left: Pixels, colour: Hsla, cx: &App) -> TitleBar {
    let is_touch = touch::is_on(cx);
    let (left, right) = if is_touch {
        (px(4.), px(4.))
    } else {
        (left, px(8.))
    };
    let content = div().absolute().inset_0().h_flex().pr(right).child(content);
    TitleBar::new()
        .window_controls(!is_touch)
        .h(px(if is_touch { 56. } else { 54. }))
        .pl(left)
        .border_b_0()
        .bg(colour)
        .child(div().relative().flex_1().h_full().child(content))
}

/// The title of the page, for screen readers too.
pub fn title(title: impl Into<SharedString>, size: Pixels, cx: &App) -> Div {
    let title = title.into();
    let size = if touch::is_on(cx) { px(17.) } else { size };
    div().min_w_0().child(
        div()
            .id("page-title")
            .test_support()
            .role(Role::Heading)
            .aria_level(1)
            .aria_label(title.clone())
            .truncate()
            .text_size(text(size, cx))
            .font_semibold()
            .child(title),
    )
}

/// The muted heading of a part of a page.
pub fn heading(title: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let title = title.into();
    div()
        .id(ElementId::Name(format!("heading-{title}").into()))
        .test_support()
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(title.clone())
        .map(|this| heading_text(this, cx))
        .child(title)
}

/// How the heading of a part looks.
pub fn heading_text<T: Styled>(heading: T, cx: &App) -> T {
    let heading = heading.text_color(palette(cx).muted);
    if touch::is_on(cx) {
        heading.text_size(text(px(12.), cx)).font_semibold()
    } else {
        heading.text_size(text(px(12.5), cx)).font_medium()
    }
}

/// A page with one column that scrolls.
pub fn page(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .v_flex()
        .size_full()
        .overflow_y_scroll()
        .px(px(20.))
        .py(px(28.))
}

/// A line that says how things are, which is announced when it changes.
pub fn note(id: &'static str, said: impl Into<SharedString>) -> ObservedElement<Stateful<Div>> {
    let said = said.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Status)
        .aria_label(said.clone())
        .child(said)
}

/// A choice in the row of controls under a message box.
pub fn choice(
    id: &'static str,
    picture: Icon,
    label: &'static str,
    value: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let colours = *palette(cx);
    let value = value.into();
    let (edge, gap) = match touch::is_on(cx) {
        true => (px(5.), px(5.)),
        false => (px(9.), px(7.)),
    };
    Button::new(id)
        .ghost()
        .h(row(px(32.), cx))
        .px(edge)
        .text_color(colours.soft)
        .accessibility_label(format!("{label}: {value}"))
        .child(
            div()
                .h_flex()
                .min_w_0()
                .gap(gap)
                .child(picture.size_4().flex_none())
                .child(div().min_w_0().truncate().child(value))
                .child(icon(icons::DOWN).size(px(14.)).text_color(colours.muted)),
        )
}

/// An entry of a menu. The menu closes when it is used.
pub fn entry(
    name: impl Into<SharedString>,
    picture: &[u8],
    act: impl Fn(&mut Window, &mut App) + 'static,
) -> Choice {
    Choice::new(name, act).picture(icon(picture))
}

/// A few views of the same thing, of which one shows. All are equally wide.
pub fn segments<T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: &[(&'static str, T)],
    chosen: T,
    choose: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
    cx: &App,
) -> Stateful<Div> {
    let colours = *palette(cx);
    let is_touch = touch::is_on(cx);
    let height = if is_touch { SEGMENT } else { row(px(26.), cx) };
    let front = if is_touch {
        colours.dialog_button
    } else {
        colours.selected
    };
    let buttons = options.iter().map(|(name, value)| {
        let (name, value) = (*name, *value);
        let is_chosen = value == chosen;
        let (colour, hover, text_colour) = if is_chosen {
            (front, front, colours.text)
        } else {
            (colours.raised, colours.hover, colours.muted)
        };
        let choose = choose.clone();
        let id = ElementId::Name(format!("{label}-{name}").into());
        div().flex_1().min_w_0().child(
            filled_button(id, colour, hover, text_colour, cx)
                .w_full()
                .h(height)
                .when(is_touch, |this| this.rounded(px(10.)))
                .when(is_touch && is_chosen, StyledExt::font_semibold)
                .px(px(4.))
                .text_size(text(px(if is_touch { 11.5 } else { 12.5 }), cx))
                .label(name)
                .toggled(is_chosen)
                .on_click(move |_, window, cx| choose(value, window, cx)),
        )
    });
    div()
        .id(label)
        .role(Role::Group)
        .aria_label(label)
        .flex()
        .flex_none()
        .gap(px(2.))
        .p(px(3.))
        .rounded(px(if is_touch { 12. } else { 9. }))
        .bg(colours.raised)
        .children(buttons)
}

/// A picture that says something, with the words for it.
pub fn sign(
    id: impl Into<ElementId>,
    picture: &[u8],
    size: Pixels,
    colour: Hsla,
    label: impl Into<SharedString>,
) -> ObservedElement<Stateful<Div>> {
    sign_of(id, icon(picture).size(size).text_color(colour), label)
}

/// As [`sign`], for a picture that has its size and colour.
pub fn sign_of(
    id: impl Into<ElementId>,
    picture: Icon,
    label: impl Into<SharedString>,
) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .role(Role::Image)
        .aria_label(label.into())
        .flex_none()
        .child(picture)
}

/// The symbol of a group, also of chats that are in none.
pub fn symbol(group: Option<(Option<GroupId>, &Group)>, size: Pixels, cx: &App) -> Icon {
    let symbol = match group {
        Some((Some(_), group)) => group_symbol(&group.icon, &group.colour, cx),
        _ => no_group_symbol(cx),
    };
    symbol.size(text(size, cx)).flex_none()
}

/// The picture of an assistant.
pub fn assistant_picture(icon: &str, colour: &str, size: Pixels, cx: &App) -> impl IntoElement {
    let dark = rgb(0x17181c);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(text(size, cx))
        .rounded_full()
        .bg(ui_appearance::group_colour(colour))
        .child(
            ui_appearance::group_icon(icon)
                .size(text(size * 0.62, cx))
                .text_color(dark),
        )
}

/// Several lines of one row, each cut off where the row ends.
pub fn one_line(content: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().child(content.into())
}

/// Where a workspace stands, unless it is settled.
pub fn stage_sign(stage: Stage, cx: &App) -> Option<AnyElement> {
    let colours = *palette(cx);
    let (picture, colour) = match stage {
        Stage::NeedsInput => (icons::NEEDS_INPUT, colours.warning),
        Stage::Failed => (icons::FAILED, colours.bad),
        Stage::ToReview => (icons::CHECK, colours.good),
        Stage::Working => (icons::WORKING, colours.accent),
        Stage::Settled => return None,
    };
    Some(sign("stage", picture, px(16.), colour, stage.name()).into_any_element())
}

/// The name of the last folder of a path.
pub fn folder_name(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    let name = path.rsplit('/').next().unwrap_or_default();
    if name.is_empty() { "/" } else { name }
}

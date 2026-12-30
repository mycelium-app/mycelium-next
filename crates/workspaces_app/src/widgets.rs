//! The parts that several pages draw.

use gpui_kit::{
    base::ObservedElement,
    component::{
        Icon, StyledExt, TitleBar,
        button::{Button, ButtonVariants},
        menu::{PopupMenu, PopupMenuItem},
    },
    *,
};
use runtime_protocol::{id::GroupId, settings::Group};
use ui_appearance::{filled_button, group_symbol, no_group_symbol, palette, row, text};

use crate::{
    icons::{self, icon},
    listing::Stage,
};

pub const PAGE_WIDTH: Pixels = px(760.);

/// The bar at the top of a page or a panel. Its content never gets wider than the bar.
pub fn title_bar(content: impl IntoElement, left: Pixels, colour: Hsla) -> TitleBar {
    let content = div()
        .absolute()
        .inset_0()
        .h_flex()
        .pr(px(8.))
        .child(content);
    TitleBar::new()
        .h(px(54.))
        .pl(left)
        .border_b_0()
        .bg(colour)
        .child(div().relative().flex_1().h_full().child(content))
}

/// The title of the page, for screen readers too.
pub fn title(title: impl Into<SharedString>, size: Pixels, cx: &App) -> Div {
    let title = title.into();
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
        .text_size(text(px(12.5), cx))
        .font_medium()
        .text_color(palette(cx).muted)
        .child(title)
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
    Button::new(id)
        .ghost()
        .h(row(px(32.), cx))
        .px(px(9.))
        .text_color(colours.soft)
        .accessibility_label(format!("{label}: {value}"))
        .child(
            div()
                .h_flex()
                .min_w_0()
                .gap(px(7.))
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
) -> PopupMenuItem {
    PopupMenuItem::new(name)
        .icon(icon(picture))
        .on_click(move |_, window, cx| act(window, cx))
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
    let buttons = options.iter().map(|(name, value)| {
        let (name, value) = (*name, *value);
        let is_chosen = value == chosen;
        let (colour, hover, text_colour) = if is_chosen {
            (colours.selected, colours.selected, colours.text)
        } else {
            (colours.raised, colours.hover, colours.muted)
        };
        let choose = choose.clone();
        let id = ElementId::Name(format!("{label}-{name}").into());
        div().flex_1().min_w_0().child(
            filled_button(id, colour, hover, text_colour, cx)
                .w_full()
                .h(row(px(26.), cx))
                .px(px(4.))
                .text_size(text(px(12.5), cx))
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
        .rounded(px(9.))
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
    div()
        .id(id)
        .test_support()
        .role(Role::Image)
        .aria_label(label.into())
        .flex_none()
        .child(icon(picture).size(size).text_color(colour))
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

/// Adds the entries that there are.
pub fn with_items(menu: PopupMenu, items: impl IntoIterator<Item = PopupMenuItem>) -> PopupMenu {
    items.into_iter().fold(menu, PopupMenu::item)
}

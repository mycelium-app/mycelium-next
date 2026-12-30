//! The parts that several pages draw.

use std::rc::Rc;

use gpui_kit::{
    base::ObservedElement,
    component::{
        Icon, Sizable, StyledExt, TitleBar, WindowExt,
        button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants},
        dialog::DialogId,
        input::{Input, InputState},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{id::GroupId, settings::Group};
use ui_appearance::{group_symbol, no_group_symbol, palette, row, spoken, text};

use crate::{
    icons::{self, icon},
    listing::Stage,
};

pub const DIALOG_WIDTH: Pixels = px(480.);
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

/// A control under its label.
pub fn field(label: impl Into<SharedString>, control: impl IntoElement, cx: &App) -> Div {
    div()
        .v_flex()
        .min_w_0()
        .gap(px(5.))
        .child(
            div()
                .text_size(text(px(13.), cx))
                .text_color(palette(cx).muted)
                .child(label.into()),
        )
        .child(control)
}

/// A field to type in, with what is wrong under it.
pub fn text_field(
    label: &'static str,
    input: &Entity<InputState>,
    error: Option<&SharedString>,
    cx: &App,
) -> Div {
    let control = text_box(label, input, cx);
    field(label, control, cx).children(error.cloned().map(|error| problem(label, error, cx)))
}

/// A field to type in, for a place that shows what it is in another way.
pub fn text_box(label: impl Into<SharedString>, input: &Entity<InputState>, cx: &App) -> Div {
    div()
        .min_h(row(px(34.), cx))
        .rounded(px(8.))
        .bg(palette(cx).raised)
        .child(Input::new(input).appearance(false).aria_label(label))
}

/// What went wrong and how to fix it.
pub fn problem(
    id: &'static str,
    problem: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let problem = problem.into();
    div()
        .id(ElementId::Name(format!("problem-{id}").into()))
        .test_support()
        .role(Role::Alert)
        .aria_label(problem.clone())
        .h_flex()
        .items_start()
        .gap_2()
        .text_size(text(px(13.), cx))
        .text_color(palette(cx).bad)
        .child(icon(icons::FAILED).size_4().flex_none().mt(px(1.)))
        .child(div().min_w_0().child(problem))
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

/// A button of this colour.
pub fn filled(id: impl Into<ElementId>, colour: Hsla, hover: Hsla, cx: &App) -> Button {
    let look = ButtonCustomVariant::new(cx)
        .foreground(palette(cx).text)
        .hover(hover)
        .active(hover);
    Button::new(id).custom(look).bg(colour)
}

/// A button that is not the main one.
pub fn quiet(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let colours = *palette(cx);
    filled(id, colours.dialog_button, colours.dialog_button_hover, cx)
        .h(row(px(30.), cx))
        .px(px(11.))
        .label(label.into())
}

/// The main button of a page or a dialog.
pub fn main_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id).primary().label(label.into())
}

/// A button that is only a picture.
pub fn picture_button(
    id: impl Into<ElementId>,
    picture: &[u8],
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    Button::new(id)
        .ghost()
        .small()
        .icon(icon(picture))
        .accessibility_label(label.clone())
        .tooltip(label)
}

/// Shows the chosen value. The caller adds the menu.
pub fn select(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    picture: Option<Icon>,
    value: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let colours = *palette(cx);
    let (label, value) = (label.into(), value.into());
    filled(id, colours.raised, colours.hover, cx)
        .h(row(px(34.), cx))
        .w_full()
        .px(px(11.))
        .accessibility_label(format!("{label}: {value}"))
        .child(
            div()
                .h_flex()
                .w_full()
                .gap_2()
                .children(picture.map(|picture| picture.size_4().flex_none()))
                .child(div().flex_1().min_w_0().truncate().child(value))
                .child(icon(icons::DOWN).size_4().text_color(colours.muted)),
        )
}

/// Opens a menu of the options, with the chosen one checked.
pub fn pick<T: Clone + PartialEq + 'static>(
    button: Button,
    options: Vec<(SharedString, T)>,
    chosen: Option<T>,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let choose = Rc::new(choose);
    button.dropdown_menu(move |menu, _, _| {
        options
            .iter()
            .fold(menu.scrollable(true), |menu, (name, value)| {
                let (choose, value) = (choose.clone(), value.clone());
                menu.item(
                    PopupMenuItem::new(name.clone())
                        .checked(Some(&value) == chosen.as_ref())
                        .on_click(move |_, window, cx| choose(value.clone(), window, cx)),
                )
            })
    })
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
            filled(id, colour, hover, cx)
                .w_full()
                .h(row(px(26.), cx))
                .px(px(4.))
                .text_color(text_colour)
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

/// Something in a list that opens when it is pressed.
pub fn link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_shown: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    div()
        .id(id)
        .test_support()
        .role(Role::Link)
        .aria_label(label.into())
        .aria_selected(is_shown)
        .focusable()
        .tab_index(0)
        .h_flex()
        .flex_none()
        .min_w_0()
        .rounded(px(7.))
        .cursor_pointer()
        .text_color(colours.soft)
        .hover(|style| style.bg(colours.hover))
        .focus_visible(|style| style.bg(colours.hover))
        .when(is_shown, |this| {
            this.bg(colours.selected).text_color(colours.text)
        })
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

/// A button for something that cannot be undone.
pub fn danger(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let colours = *palette(cx);
    Button::new(id)
        .ghost()
        .h(row(px(30.), cx))
        .px(px(10.))
        .text_color(colours.bad)
        .label(label.into())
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

pub fn dialog_footer() -> Div {
    div().h_flex().justify_end().gap_2()
}

pub fn cancel(cx: &App) -> Button {
    quiet("cancel", "Cancel", cx).on_click(|_, window, cx| window.close_dialog(cx))
}

/// A dialog around a view that draws its own fields and buttons. `submit` runs
/// when Enter is pressed in a field.
pub fn open_dialog(
    title: impl Into<SharedString>,
    width: Pixels,
    view: impl Into<AnyView>,
    submit: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, view) = (title.into(), view.into());
    let submit = Rc::new(submit);
    window.open_dialog(cx, move |dialog, _, cx| {
        let submit = submit.clone();
        dialog
            .title(
                div()
                    .text_size(text(px(17.), cx))
                    .font_semibold()
                    .child(title.clone()),
            )
            .w(width)
            .centered()
            .bg(palette(cx).dialog)
            .text_size(text(px(14.), cx))
            .border_0()
            .close_button(false)
            .overlay_closable(false)
            .on_ok(move |_, window, cx| {
                submit(window, cx);
                false
            })
            .child({
                let content = div().child(view.clone());
                spoken(content, "dialog-content", Role::Group, title.clone())
            })
    });
}

/// Asks before something is done that is hard to undo.
pub fn confirm(
    title: String,
    consequence: &'static str,
    action: &'static str,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut Window, &mut App) + 'static,
) -> DialogId {
    let act = Rc::new(act);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let act = act.clone();
        dialog
            .title(title.clone())
            .description(consequence)
            .ok_text(action)
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                act(window, cx);
                true
            })
    })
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

/// A button, and joined to it one with a menu of what else can be done.
pub fn split(
    button: Button,
    more: Button,
    label: &'static str,
    menu: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> Div {
    div()
        .h_flex()
        .flex_none()
        .gap(px(1.))
        .child(button.rounded_r(px(0.)))
        .child(
            more.rounded_l(px(0.))
                .px(px(7.))
                .accessibility_label(label)
                .tooltip(label)
                .child(icon(icons::DOWN).size(px(14.)))
                .dropdown_menu_with_anchor(Anchor::TopRight, menu),
        )
}

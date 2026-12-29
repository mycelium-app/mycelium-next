//! The parts that several pages draw.

use std::{fmt::Display, rc::Rc};

use gpui_kit::{
    base::ObservedElement,
    component::{
        Sizable, StyledExt, WindowExt,
        button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants},
        input::{Input, InputState},
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use memory_protocol::memory::Place;
use ui_appearance::{group_tile, palette, row, text};

use crate::{
    icons::{self, icon},
    memories::Memories,
};

pub const DIALOG_WIDTH: Pixels = px(520.);
const TILE: Pixels = px(22.);
const WIDEST_MENU: Pixels = px(500.);

/// The one heading of the first level that a page or a panel has.
pub fn title(
    name: impl Into<SharedString>,
    size: Pixels,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let name = name.into();
    div()
        .id(ElementId::Name(format!("title-{name}").into()))
        .test_support()
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(name.clone())
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(text(size, cx))
        .font_semibold()
        .child(name)
}

/// A quiet heading over a list.
pub fn list_heading(name: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let name = name.into();
    div()
        .id(ElementId::Name(format!("heading-{name}").into()))
        .test_support()
        .role(Role::Heading)
        .aria_level(2)
        .aria_label(name.clone())
        .text_size(text(px(12.5), cx))
        .text_color(palette(cx).muted)
        .font_medium()
        .child(name)
}

pub fn icon_button(id: impl Into<ElementId>, picture: &[u8], label: impl Display) -> Button {
    let label = label.to_string();
    Button::new(id)
        .ghost()
        .icon(icon(picture))
        .accessibility_label(label.clone())
        .tooltip(label)
}

/// Opens the menu of the thing that `label` names.
pub fn more(id: impl Into<ElementId>, label: impl Display) -> Button {
    icon_button(id, icons::MORE, format!("More for {label}"))
}

/// The picture of whose memory it is. It has no name of its own.
pub fn tile(place: Place, memories: &Memories, cx: &App) -> AnyElement {
    let group = match place {
        Place::EveryGroup => None,
        Place::Group(group) => memories.group(group),
    };
    if let Some(group) = group {
        return group_tile(&group.icon, &group.colour, TILE, cx).into_any_element();
    }

    let colours = palette(cx);
    let size = text(TILE, cx);
    div()
        .h_flex()
        .flex_none()
        .justify_center()
        .size(size)
        .rounded(size * 0.3)
        .bg(colours.chip)
        .text_color(colours.soft)
        .child(icon(icons::MEMORIES).size(size * 0.65))
        .into_any_element()
}

/// Something in a list that can be opened. The caller says what is in it.
pub fn entry(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    is_shown: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    div()
        .id(id)
        .test_support()
        .role(Role::Link)
        .aria_label(name)
        .aria_selected(is_shown)
        .focusable()
        .tab_index(0)
        .rounded(px(7.))
        .cursor_pointer()
        .hover(|style| style.bg(colours.hover))
        .focus_visible(|style| style.bg(colours.hover))
        .when(is_shown, |this| this.bg(colours.selected))
}

/// A quiet line under or beside the text of a row.
pub fn small(line: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(text(px(12.5), cx))
        .text_color(palette(cx).muted)
        .child(line.into())
}

/// What a page says when it has nothing to list.
pub fn nothing(text: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let text = text.into();
    div()
        .id("nothing")
        .test_support()
        .role(Role::Status)
        .aria_label(text.clone())
        .px(px(24.))
        .py_2()
        .text_color(palette(cx).muted)
        .child(text)
}

/// A strip that says what is wrong with all that is shown.
pub fn banner(
    id: &'static str,
    text: impl Into<SharedString>,
    remedy: Option<Button>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let text = text.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Alert)
        .aria_label(text.clone())
        .h_flex()
        .flex_none()
        .flex_wrap()
        .gap(px(10.))
        .px(px(24.))
        .py(px(9.))
        .bg(colours.banner)
        .text_color(colours.on_banner)
        .child(icon(icons::WARNING).size_4().flex_none())
        .child(div().flex_1().min_w(px(180.)).child(text))
        .children(remedy)
}

/// What went wrong and how to fix it.
pub fn problem(text: impl Into<SharedString>, cx: &App) -> ObservedElement<Stateful<Div>> {
    let text = text.into();
    div()
        .id("problem")
        .test_support()
        .role(Role::Alert)
        .aria_label(text.clone())
        .h_flex()
        .items_start()
        .gap_2()
        .text_color(palette(cx).bad)
        .child(icon(icons::WARNING).size_4().flex_none().mt(px(2.)))
        .child(div().flex_1().min_w_0().child(text))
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

/// What a field to type in stands on.
pub fn field_box(cx: &App) -> Div {
    let colours = *palette(cx);
    div()
        .bg(colours.raised)
        .border_b_1()
        .border_color(colours.control)
}

/// A field for a name. The button behind it lists the names that exist, and
/// `choose` gets the one that was picked.
pub fn name_field(
    label: &'static str,
    input: &Entity<InputState>,
    names: Vec<SharedString>,
    choose: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let choose = Rc::new(choose);
    let id = ElementId::Name(format!("{label}-names").into());
    let button = Button::new(id)
        .ghost()
        .small()
        .icon(icon(icons::DOWN))
        .accessibility_label(format!("{label}s that exist"));
    let button = (!names.is_empty()).then(|| {
        button.dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, _| {
            let menu = menu.max_w(widest_menu(window));
            names.iter().fold(menu.scrollable(true), |menu, name| {
                let (choose, name) = (choose.clone(), name.clone());
                let item = PopupMenuItem::new(name.clone());
                menu.item(item.on_click(move |_, window, cx| choose(name.clone(), window, cx)))
            })
        })
    });
    let control = field_box(cx)
        .h_flex()
        .h(row(px(34.), cx))
        .pr_1()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).appearance(false).aria_label(label)),
        )
        .children(button);
    field(label, control, cx)
}

/// Keeps a menu of long names within a narrow window.
fn widest_menu(window: &Window) -> Pixels {
    WIDEST_MENU.min(window.viewport_size().width - px(32.))
}

/// Shows the chosen one of a few, and opens a menu of all.
pub fn select<T: Clone + PartialEq + 'static>(
    id: impl Into<ElementId>,
    label: impl Display,
    options: Vec<(SharedString, T)>,
    chosen: &T,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colours = *palette(cx);
    let chosen = chosen.clone();
    let shown = options.iter().find(|(_, value)| *value == chosen);
    let shown = shown.map(|(name, _)| name.clone()).unwrap_or_default();
    let choose = Rc::new(choose);
    filled(id, colours.raised, colours.hover, cx)
        .h(row(px(34.), cx))
        .w_full()
        .px(px(10.))
        .rounded_none()
        .border_b_1()
        .border_color(colours.control)
        .accessibility_label(format!("{label}: {shown}"))
        .child(
            div()
                .h_flex()
                .w_full()
                .gap_2()
                .child(div().flex_1().min_w_0().truncate().child(shown))
                .child(icon(icons::DOWN).size_4().text_color(colours.muted)),
        )
        .dropdown_menu(move |menu, window, _| {
            let menu = menu.max_w(widest_menu(window));
            options
                .iter()
                .fold(menu.scrollable(true), |menu, (name, value)| {
                    let (choose, value) = (choose.clone(), value.clone());
                    let item = PopupMenuItem::new(name.clone()).checked(value == chosen);
                    menu.item(item.on_click(move |_, window, cx| choose(value.clone(), window, cx)))
                })
        })
        .into_any_element()
}

/// A button that is not the main one of its place.
pub fn quiet(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let colours = *palette(cx);
    filled(id, colours.dialog_button, colours.dialog_button_hover, cx)
        .h(row(px(32.), cx))
        .px(px(14.))
        .label(label)
}

pub fn main_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    Button::new(id)
        .primary()
        .h(row(px(32.), cx))
        .px(px(14.))
        .label(label)
}

fn filled(id: impl Into<ElementId>, colour: Hsla, hover: Hsla, cx: &App) -> Button {
    let look = ButtonCustomVariant::new(cx)
        .foreground(palette(cx).text)
        .hover(hover)
        .active(hover);
    Button::new(id).custom(look).bg(colour)
}

/// The buttons at the end of a dialog.
pub fn dialog_footer(main: Button, cx: &App) -> Div {
    let cancel = quiet("cancel", "Cancel", cx);
    div()
        .h_flex()
        .justify_end()
        .gap_2()
        .pt_2()
        .child(cancel.on_click(|_, window, cx| window.close_dialog(cx)))
        .child(main)
}

/// A dialog around a view that draws its own fields and buttons. `submit` runs
/// when Enter is pressed in a field.
pub fn open_dialog(
    title: impl Into<SharedString>,
    view: impl Into<AnyView>,
    submit: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, view, submit) = (title.into(), view.into(), Rc::new(submit));
    window.open_dialog(cx, move |dialog, _, cx| {
        let submit = submit.clone();
        dialog
            .title(title.clone())
            .w(DIALOG_WIDTH)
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
            .child(view.clone())
    });
}

/// Asks before something is done to many things at once.
pub fn confirm(
    title: String,
    consequence: &'static str,
    action: &'static str,
    window: &mut Window,
    cx: &mut App,
    act: impl Fn(&mut App) + 'static,
) {
    let act = Rc::new(act);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let act = act.clone();
        dialog
            .centered()
            .title(title.clone())
            .description(consequence)
            .ok_text(action)
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("Cancel")
            .show_cancel(true)
            .on_ok(move |_, _, cx| {
                act(cx);
                true
            })
    });
}

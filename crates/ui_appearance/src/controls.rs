//! Buttons, links and entries of lists, as every app shows them.

use std::rc::Rc;

use gpui_kit::{
    Anchor, App, BoxShadow, Context, Div, ElementId, FontWeight, Hsla, InteractiveElement,
    ParentElement, Pixels, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    TestSupportExt, Window,
    base::ObservedElement,
    component::{
        Disableable, FocusableExt, Icon, StyledExt,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::FluentBuilder,
    px, transparent_black,
};

use crate::theme::{palette, row, text};

const LINE: Pixels = px(2.);
const RADIUS: Pixels = px(8.);
/// The most a menu takes of the width, so that long names can be read.
const MENU: Pixels = px(500.);

/// Shows a line around a control while the keyboard is on it.
pub fn focus_line<T: InteractiveElement>(control: T, cx: &App) -> T {
    let colours = *palette(cx);
    control.focus_visible(|mut style| {
        style.box_shadow = Some(vec![
            BoxShadow::new(px(0.), px(0.), colours.accent).spread_radius(LINE * 2.),
            BoxShadow::new(px(0.), px(0.), colours.background).spread_radius(LINE),
        ]);
        style
    })
}

/// As [`focus_line`], but within the edge, for what has no room around it.
pub fn focus_line_inside<T: InteractiveElement>(control: T, cx: &App) -> T {
    let line = line_inside(cx);
    control.focus_visible(|mut style| {
        style.box_shadow = Some(line);
        style
    })
}

pub(crate) fn line_inside(cx: &App) -> Vec<BoxShadow> {
    let line = BoxShadow::new(px(0.), px(0.), palette(cx).accent);
    vec![line.spread_radius(LINE).inset()]
}

/// A button of these colours, for a control that no other function here draws.
pub fn filled_button(
    id: impl Into<ElementId>,
    colour: Hsla,
    hover: Hsla,
    front: Hsla,
    cx: &App,
) -> Button {
    let look = ButtonCustomVariant::new(cx)
        .foreground(front)
        .hover(hover)
        .active(hover);
    let button = Button::new(id)
        .custom(look)
        .focus_ring(false)
        .bg(colour)
        .text_color(front)
        .rounded(RADIUS)
        .cursor_pointer();
    focus_line(button, cx)
}

fn worded(button: Button, label: impl Into<SharedString>, cx: &App) -> Button {
    let label = label.into();
    button
        .h(row(px(32.), cx))
        .px(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .accessibility_label(label.clone())
        .child(words(cx).truncate().child(label))
}

/// The kit makes the words in a button smaller than those around it.
fn words(cx: &App) -> Div {
    div().min_w_0().text_size(text(px(14.), cx))
}

/// The main button of a page or a dialog.
pub fn main_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let colours = *palette(cx);
    let (colour, hover) = (colours.accent, colours.accent_hover);
    let button = filled_button(id, colour, hover, colours.on_accent, cx);
    worded(button, label, cx)
}

/// A button that is not the main one of its place.
pub fn quiet_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let colours = *palette(cx);
    let (colour, hover) = (colours.dialog_button, colours.dialog_button_hover);
    let button = filled_button(id, colour, hover, colours.text, cx);
    worded(button, label, cx)
}

/// A button for something that is hard to undo.
pub fn delete_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    let colours = *palette(cx);
    let (colour, hover) = (colours.danger, colours.danger_hover);
    let button = filled_button(id, colour, hover, colours.on_danger, cx);
    worded(button, label, cx)
}

/// A button that is only a picture. `label` says what it does.
pub fn icon_button(
    id: impl Into<ElementId>,
    picture: &[u8],
    label: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let label = label.into();
    let button = Button::new(id)
        .ghost()
        .focus_ring(false)
        .icon(Icon::default().data(picture))
        .accessibility_label(label.clone())
        .tooltip(label)
        .size(row(px(32.), cx))
        .text_color(palette(cx).soft)
        .rounded(RADIUS)
        .cursor_pointer();
    focus_line(button, cx)
}

/// As [`icon_button`], for a row that is too low for it.
pub fn small_icon_button(
    id: impl Into<ElementId>,
    picture: &[u8],
    label: impl Into<SharedString>,
    cx: &App,
) -> Button {
    icon_button(id, picture, label, cx).size(row(px(24.), cx))
}

/// A button, and joined to it one like it with a menu of what else can be
/// done, which `label` names.
pub fn split_button(
    button: Button,
    more: Button,
    label: &'static str,
    menu: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    cx: &App,
) -> Div {
    let more = more
        .h(row(px(32.), cx))
        .px(px(8.))
        .rounded_l(px(0.))
        .accessibility_label(label)
        .tooltip(label)
        .child(down(cx));
    div()
        .h_flex()
        .flex_none()
        .gap(px(1.))
        .child(button.rounded_r(px(0.)))
        .child(more.dropdown_menu_with_anchor(Anchor::TopRight, menu))
}

/// Shows that what the button started goes on. It keeps its colours and its
/// word, and cannot be pressed again.
pub fn busy(button: Button, is_busy: bool) -> Button {
    button.when(is_busy, |button| {
        button.loading(true).disabled(true).cursor_default()
    })
}

/// A button that does nothing now, if `is_off`.
pub fn unavailable(button: Button, is_off: bool) -> Button {
    button.when(is_off, |button| {
        button.disabled(true).cursor_default().opacity(0.5)
    })
}

/// Shows the chosen value. The caller adds the menu, such as with [`pick`].
pub fn select(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    picture: Option<Icon>,
    value: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let colours = *palette(cx);
    let (label, value) = (label.into(), value.into());
    let look = ButtonCustomVariant::new(cx)
        .color(colours.control)
        .foreground(colours.text)
        .hover(colours.hover)
        .active(colours.hover);
    filled_button(id, colours.raised, colours.hover, colours.text, cx)
        .custom(look)
        .h_auto()
        .min_h(row(px(34.), cx))
        .w_full()
        .px(px(10.))
        .py(px(6.))
        .border_1()
        .border_color(colours.control)
        .accessibility_label(format!("{label}: {value}"))
        .child(
            div()
                .h_flex()
                .w_full()
                .gap_2()
                .children(picture.map(|picture| picture.size_4().flex_none()))
                .child(words(cx).flex_1().whitespace_normal().child(value))
                .child(down(cx).text_color(colours.muted)),
        )
}

/// Opens a menu of the options, each with whether it is chosen.
pub fn pick<T: Clone + 'static>(
    button: Button,
    options: Vec<(SharedString, T, bool)>,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> impl gpui_kit::IntoElement {
    let options = options.into_iter();
    let options = options.map(|(name, value, is_chosen)| (None, name, value, is_chosen));
    pick_pictured(button, options.collect(), choose)
}

/// As [`pick`], with a picture before the options that have one. The chosen one has its
/// tick there.
pub fn pick_pictured<T: Clone + 'static>(
    button: Button,
    options: Vec<(Option<Icon>, SharedString, T, bool)>,
    choose: impl Fn(T, &mut Window, &mut App) + 'static,
) -> impl gpui_kit::IntoElement {
    let choose = Rc::new(choose);
    button.dropdown_menu(move |menu, window, _| {
        let widest = MENU.min(window.viewport_size().width - px(32.));
        options.iter().fold(
            menu.max_w(widest).scrollable(true),
            |menu, (picture, name, value, is_chosen)| {
                let (choose, value) = (choose.clone(), value.clone());
                menu.item(
                    PopupMenuItem::new(name.clone())
                        .when_some(picture.clone(), PopupMenuItem::icon)
                        .checked(*is_chosen)
                        .on_click(move |_, window, cx| choose(value.clone(), window, cx)),
                )
            },
        )
    })
}

fn down(cx: &App) -> Icon {
    let picture = Icon::default().data(include_bytes!("../icons/down.svg"));
    picture.size(text(px(14.), cx)).flex_none()
}

/// Words that open something. `label` is what a screen reader says. Around the
/// words is room for the focus line, which a negative margin takes back: a caller
/// that needs a margin puts the link in an element of its own.
///
/// Enter on it opens it, and does not also submit the dialog around it.
pub fn link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let accent = palette(cx).accent;
    let room = LINE * 2.;
    opens(id, label)
        .flex()
        .items_center()
        .min_h(px(24.) + room * 2.)
        .m(-room)
        .p(LINE)
        .border_2()
        .border_color(transparent_black())
        .rounded(px(4.) + room)
        .text_color(accent)
        .hover(|style| style.underline())
        .focus_visible(|style| style.border_color(accent))
}

/// Something in a list that opens what it names. The caller says what is in
/// it, and makes it higher where it has two lines. The one that is shown keeps
/// its colour while the pointer is on it.
pub fn list_entry(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    is_shown: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let entry = opens(id, label)
        .aria_selected(is_shown)
        .h_flex()
        .flex_none()
        .min_w_0()
        .min_h(row(px(32.), cx))
        .px(px(10.))
        .rounded(px(7.))
        .map(|entry| {
            if is_shown {
                entry.bg(colours.selected).text_color(colours.text)
            } else {
                entry
                    .text_color(colours.soft)
                    .hover(|style| style.bg(colours.hover).text_color(colours.text))
            }
        });
    focus_line_inside(entry, cx)
}

fn opens(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .role(Role::Link)
        .aria_label(label.into())
        .focusable()
        .tab_index(0)
        .cursor_pointer()
        .on_key_down(|event, window, _| {
            let keystroke = &event.keystroke;
            if keystroke.key == "enter" && !keystroke.modifiers.modified() {
                window.prevent_default();
            }
        })
}

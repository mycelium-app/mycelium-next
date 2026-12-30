//! The parts that several pages draw.

use std::rc::Rc;

use gpui_kit::{
    base::ObservedElement,
    component::{
        StyledExt,
        button::Button,
        input::InputState,
        menu::{DropdownMenu, PopupMenuItem},
    },
    *,
};
use memory_protocol::memory::Place;
use ui_appearance::{TextBox, field, group_tile, palette, problem, small_icon_button, text};

use crate::{
    icons::{self, icon},
    memories::Memories,
};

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

/// A field for a name. The button behind it lists the names that exist, and
/// `choose` gets the one that was picked.
pub fn name_field(
    label: &'static str,
    input: &Entity<InputState>,
    error: Option<&SharedString>,
    names: Vec<SharedString>,
    choose: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let choose = Rc::new(choose);
    let id = ElementId::Name(format!("{label}-names").into());
    let button = small_icon_button(id, icons::DOWN, format!("{label}s that exist"), cx);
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
    let control = TextBox::new(label, input)
        .wrong(error.is_some())
        .children(button.map(|button| div().flex_none().pr_1().child(button)));
    let error = error.map(|error| problem(label, error.clone(), cx));
    field(label, control, cx).children(error)
}

/// Keeps a menu of long names within a narrow window.
fn widest_menu(window: &Window) -> Pixels {
    WIDEST_MENU.min(window.viewport_size().width - px(32.))
}

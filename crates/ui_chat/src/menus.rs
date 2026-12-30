//! Menus that have more menus in them, for every app.

use gpui_kit::{
    component::{
        Icon, IconName, StyledExt,
        menu::{PopupMenu, PopupMenuItem},
    },
    *,
};
use ui_appearance::text;

const FITS_BESIDE: Pixels = px(640.);
const WIDEST: Pixels = px(500.);

/// Adds what `items` adds as a menu that opens beside an entry, and never over it. The
/// entry has the name of the menu, and what is chosen in it now. Where the window has no
/// room for that, they are listed under a heading with only the name.
pub fn with_submenu(
    menu: PopupMenu,
    icon: Option<Icon>,
    name: &str,
    chosen: Option<&str>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    items: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> PopupMenu {
    let widest = widest(window);
    let menu = menu.max_w(widest);
    if opens_beside(window) {
        let label = match chosen {
            Some(chosen) => format!("{name}: {chosen}"),
            None => name.to_owned(),
        };
        return menu.submenu_with_icon(icon, label, window, cx, move |menu, window, cx| {
            items(menu.max_w(widest), window, cx)
        });
    }

    let shown = SharedString::from(name.to_owned());
    let label = shown.clone();
    let heading = PopupMenuItem::element(move |window, cx| {
        div()
            .max_w(room_in_entry(window))
            .truncate()
            .text_size(text(px(12.), cx))
            .font_semibold()
            .child(shown.clone())
    })
    .accessibility_label(label)
    .disabled(true);
    let heading = match icon {
        Some(icon) => heading.icon(icon),
        None => heading,
    };
    let menu = menu.scrollable(true).separator().item(heading);
    items(menu, window, cx).separator()
}

/// An entry that is shortened to the room of its menu.
pub fn entry(name: impl Into<SharedString>, label: impl Into<SharedString>) -> PopupMenuItem {
    let name = name.into();
    PopupMenuItem::element(move |window, _| {
        div()
            .max_w(room_in_entry(window))
            .truncate()
            .child(name.clone())
    })
    .accessibility_label(label)
}

/// Ticks an `entry` if it is what is chosen now. gpui-component opens a long menu at
/// what is checked, so that one list of several menus would not open at its top. There
/// the entry has the same tick, and its accessible name says that it is chosen.
pub fn ticked(mut item: PopupMenuItem, is_chosen: bool, window: &Window) -> PopupMenuItem {
    if opens_beside(window) || !is_chosen {
        return item.checked(is_chosen);
    }

    if let PopupMenuItem::ElementItem {
        accessibility_label: Some(label),
        ..
    } = &mut item
    {
        *label = format!("{label}, chosen").into();
    }

    item.icon(IconName::Check)
}

/// The accessible name of an entry in the menu `of`. It has the name of that menu if
/// the entries of several are in one list.
pub fn label_in(of: &str, name: &str, window: &Window) -> String {
    if opens_beside(window) {
        name.to_owned()
    } else {
        format!("{of}, {name}")
    }
}

/// The room beside the icon of an entry.
pub fn room_in_entry(window: &Window) -> Pixels {
    widest(window) - window.rem_size() * 3.
}

pub fn opens_beside(window: &Window) -> bool {
    window.viewport_size().width >= FITS_BESIDE
}

/// With a third of the window for each menu, there is always room for a second one on
/// one side of the first.
fn widest(window: &Window) -> Pixels {
    let room = window.viewport_size().width;
    let widest = if opens_beside(window) {
        (room - px(24.)) / 3.
    } else {
        room - px(16.)
    };
    widest.min(WIDEST)
}

use gpui_kit::{App, IntoElement, Pixels, component::Icon};

use crate::group::{coloured_symbol, coloured_tile};

/// The name and label of every icon a node can have. It has the colours of groups.
pub const NODE_ICONS: [(&str, &str); 8] = [
    ("laptop", "Laptop"),
    ("desktop", "Desktop"),
    ("server", "Server"),
    ("phone", "Phone"),
    ("tablet", "Tablet"),
    ("box", "Box"),
    ("cloud", "Cloud"),
    ("shield", "Shield"),
];

/// The icon with this name, or a server.
pub fn node_icon(name: &str) -> Icon {
    let picture: &[u8] = match name {
        "laptop" => include_bytes!("../icons/laptop.svg"),
        "desktop" => include_bytes!("../icons/desktop.svg"),
        "phone" => include_bytes!("../icons/phone.svg"),
        "tablet" => include_bytes!("../icons/tablet.svg"),
        "box" => include_bytes!("../icons/box.svg"),
        "cloud" => include_bytes!("../icons/cloud.svg"),
        "shield" => include_bytes!("../icons/shield.svg"),
        _ => include_bytes!("../icons/server.svg"),
    };
    Icon::default().data(picture)
}

/// A node's icon in its colour, for a row or a menu. It has no name of its own.
pub fn node_symbol(icon: &str, colour: &str, cx: &App) -> Icon {
    coloured_symbol(node_icon(icon), colour, cx)
}

/// A node's picture, `size` across at the default text size. It has no name of its
/// own: show the node's name beside it.
pub fn node_tile(icon: &str, colour: &str, size: Pixels, cx: &App) -> impl IntoElement + use<> {
    coloured_tile(node_icon(icon), colour, size, cx)
}

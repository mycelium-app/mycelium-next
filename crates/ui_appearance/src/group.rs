use gpui_kit::{
    App, Hsla, IntoElement, ParentElement, Pixels, Styled, component::Icon, div, hsla, px, rgb,
};

use crate::theme::{palette, text};

/// The name and label of every icon a group can have.
pub const GROUP_ICONS: [(&str, &str); 8] = [
    ("house", "House"),
    ("briefcase", "Briefcase"),
    ("code", "Code"),
    ("star", "Star"),
    ("book", "Book"),
    ("flask", "Flask"),
    ("basket", "Basket"),
    ("speech", "Speech bubble"),
];

/// The name and label of every colour a group can have.
pub const GROUP_COLOURS: [(&str, &str); 8] = [
    ("pink", "Pink"),
    ("red", "Red"),
    ("yellow", "Yellow"),
    ("green", "Green"),
    ("teal", "Teal"),
    ("blue", "Blue"),
    ("purple", "Purple"),
    ("grey", "Grey"),
];

/// The icon with this name, or a speech bubble.
pub fn group_icon(name: &str) -> Icon {
    let picture: &[u8] = match name {
        "house" => include_bytes!("../icons/house.svg"),
        "briefcase" => include_bytes!("../icons/briefcase.svg"),
        "code" => include_bytes!("../icons/code.svg"),
        "star" => include_bytes!("../icons/star.svg"),
        "book" => include_bytes!("../icons/book.svg"),
        "flask" => include_bytes!("../icons/flask.svg"),
        "basket" => include_bytes!("../icons/basket.svg"),
        _ => include_bytes!("../icons/speech.svg"),
    };
    Icon::default().data(picture)
}

/// The colour with this name, or grey.
pub fn group_colour(name: &str) -> Hsla {
    let colour = match name {
        "pink" => 0xf5a3c4,
        "red" => 0xff9f8c,
        "yellow" => 0xf2c76a,
        "green" => 0xa9dc8b,
        "teal" => 0x6fd6c4,
        "blue" => 0x8cc6ff,
        "purple" => 0xc0b2ff,
        _ => 0xa3a7b1,
    };
    rgb(colour).into()
}

/// A group's icon in its colour, for a row on the side of a window. It has no
/// name of its own.
pub fn group_symbol(icon: &str, colour: &str, cx: &App) -> Icon {
    coloured_symbol(group_icon(icon), colour, cx)
}

/// `colour` is the name of one of [`GROUP_COLOURS`].
pub(crate) fn coloured_symbol(icon: Icon, colour: &str, cx: &App) -> Icon {
    let colour = symbol_colour(group_colour(colour), palette(cx).dark);
    symbol(icon, colour, cx)
}

/// The icon of the chats that are in no group.
pub fn no_group_symbol(cx: &App) -> Icon {
    symbol(no_group_icon(), palette(cx).muted, cx)
}

fn symbol(icon: Icon, colour: Hsla, cx: &App) -> Icon {
    icon.size(text(px(16.), cx)).text_color(colour)
}

fn symbol_colour(Hsla { h, s, l, .. }: Hsla, dark: bool) -> Hsla {
    hsla(h, s, if dark { l } else { 0.32 }, 1.)
}

fn no_group_icon() -> Icon {
    Icon::default().data(include_bytes!("../icons/no_group.svg"))
}

/// A group's picture, `size` across at the default text size. It has no name
/// of its own: show the group's name beside it.
pub fn group_tile(icon: &str, colour: &str, size: Pixels, cx: &App) -> impl IntoElement + use<> {
    coloured_tile(group_icon(icon), colour, size, cx)
}

/// `colour` is the name of one of [`GROUP_COLOURS`].
pub(crate) fn coloured_tile(
    picture: Icon,
    colour: &str,
    size: Pixels,
    cx: &App,
) -> impl IntoElement + use<> {
    let (behind, front) = tile_colours(group_colour(colour));
    tile(picture, behind, front, size, cx)
}

/// The picture of the chats that are in no group.
pub fn no_group_tile(size: Pixels, cx: &App) -> impl IntoElement + use<> {
    let (behind, front) = (rgb(0x34383f).into(), rgb(0xc9ced8).into());
    tile(no_group_icon(), behind, front, size, cx)
}

fn tile_colours(Hsla { h, s, l, .. }: Hsla) -> (Hsla, Hsla) {
    let behind = hsla(h, s * 0.3, 0.22 + 0.06 * s, 1.);
    (behind, hsla(h, s, l.max(0.85), 1.))
}

fn tile(
    picture: Icon,
    behind: Hsla,
    front: Hsla,
    size: Pixels,
    cx: &App,
) -> impl IntoElement + use<> {
    let size = text(size, cx);
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(size)
        .rounded(size * 0.3)
        .bg(behind)
        .child(picture.size(size * 0.65).text_color(front))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Accent, Palette, palette::contrast};

    #[test]
    fn every_group_picture_stands_out_from_its_tile() {
        for (name, _) in GROUP_COLOURS {
            let (behind, front) = tile_colours(group_colour(name));
            assert!(contrast(front, behind) >= 4.5, "{name}");
        }
    }

    #[test]
    fn every_group_symbol_stands_out_from_its_row() {
        for dark in [true, false] {
            let colours = Palette::new(dark, Accent::Blue, None);
            for (name, _) in GROUP_COLOURS {
                let colour = symbol_colour(group_colour(name), dark);
                for under in [colours.side, colours.hover, colours.selected] {
                    let contrast = contrast(colour, under);
                    assert!(contrast >= 3., "{name}, dark {dark}: {contrast:.2}");
                }
            }
        }
    }

    #[test]
    fn every_colour_on_the_list_is_known() {
        for (name, _) in GROUP_COLOURS.iter().filter(|(name, _)| *name != "grey") {
            assert_ne!(group_colour(name), group_colour("unknown"), "{name}");
        }
    }
}

//! The pictures of the boards.

use gpui_kit::{Hsla, component::Icon, hsla, rgb};
use memory_protocol::memory::Place;

pub const ADD: &[u8] = include_bytes!("../icons/add.svg");
pub const BACK: &[u8] = include_bytes!("../icons/back.svg");
pub const BIN: &[u8] = include_bytes!("../icons/bin.svg");
pub const BOX: &[u8] = include_bytes!("../icons/box.svg");
pub const CARD: &[u8] = include_bytes!("../icons/card.svg");
pub const CHECK: &[u8] = include_bytes!("../icons/check.svg");
pub const CLOSE: &[u8] = include_bytes!("../icons/close.svg");
pub const DOWN: &[u8] = include_bytes!("../icons/down.svg");
pub const EDIT: &[u8] = include_bytes!("../icons/edit.svg");
pub const IMPORT: &[u8] = include_bytes!("../icons/import.svg");
pub const JOIN: &[u8] = include_bytes!("../icons/join.svg");
pub const KEY: &[u8] = include_bytes!("../icons/key.svg");
pub const LEAF: &[u8] = include_bytes!("../icons/leaf.svg");
pub const LIST: &[u8] = include_bytes!("../icons/list.svg");
pub const MACHINES: &[u8] = include_bytes!("../icons/machines.svg");
pub const MEMORIES: &[u8] = include_bytes!("../icons/memories.svg");
pub const MORE: &[u8] = include_bytes!("../icons/more.svg");
pub const PERSON: &[u8] = include_bytes!("../icons/person.svg");
pub const SEARCH: &[u8] = include_bytes!("../icons/search.svg");
pub const WARNING: &[u8] = include_bytes!("../icons/warning.svg");
pub const WAVES: &[u8] = include_bytes!("../icons/waves.svg");

pub fn icon(picture: &[u8]) -> Icon {
    Icon::default().data(picture)
}

/// The picture and colour of a subject. The colour is `None` for one that every
/// group knows, which looks like the rest of the list.
pub fn of_subject(place: Place, name: &str, dark: bool) -> (&'static [u8], Option<Hsla>) {
    if place == Place::EveryGroup {
        let picture = match name {
            "How you like things" => PERSON,
            "Machines" => MACHINES,
            _ => MEMORIES,
        };
        return (picture, None);
    }

    let pictures = [
        (WAVES, 0x8fd3e8),
        (CARD, 0xf2b98a),
        (BOX, 0x8ed8ac),
        (LEAF, 0xc5d86d),
    ];
    let bytes = name.to_lowercase().into_bytes().into_iter();
    let number = bytes.fold(0_usize, |number, byte| {
        number.wrapping_mul(31).wrapping_add(byte.into())
    });
    let (picture, colour) = pictures[number % pictures.len()];
    let colour: Hsla = rgb(colour).into();
    let light = if dark { colour.l } else { 0.32 };
    (picture, Some(hsla(colour.h, colour.s, light, 1.)))
}

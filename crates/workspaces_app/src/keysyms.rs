//! What a desktop gets for a key that a person presses.

use gpui_kit::{Keystroke, Modifiers};
use workspaces_protocol::keysyms::{ALT, CONTROL, SHIFT, SUPER, of_character, of_name};

/// The keys to press one after the other. Empty for a key that a desktop does not know.
pub fn of_key(key: &Keystroke) -> Vec<u32> {
    if let Some(named) = of_name(&key.key) {
        return vec![named];
    }

    let Modifiers { control, shift, .. } = key.modifiers;
    let typed = key.key_char.as_deref().filter(|_| !control);
    if let Some(typed) = typed {
        return typed.chars().map(of_character).collect();
    }

    let mut characters = key.key.chars();
    let (Some(character), None) = (characters.next(), characters.next()) else {
        return Vec::new();
    };
    let character = if shift {
        character.to_ascii_uppercase()
    } else {
        character
    };
    vec![of_character(character)]
}

/// The modifiers in a fixed order, each with whether it is held.
pub fn of_modifiers(modifiers: Modifiers) -> [(u32, bool); 4] {
    [
        (SHIFT, modifiers.shift),
        (CONTROL, modifiers.control),
        (ALT, modifiers.alt),
        (SUPER, modifiers.platform),
    ]
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_the_numbers_of_x11() {
        let cases = [
            ("a", 0x61),
            ("ctrl-a", 0x61),
            ("ctrl-shift-a", 0x41),
            ("enter", 0xff0d),
            ("shift-tab", 0xff09),
            ("space", 0x20),
            ("f", 0x66),
            ("f1", 0xffbe),
            ("f12", 0xffc9),
            ("delete", 0xffff),
        ];
        for (key, expected) in cases {
            let key = Keystroke::parse(key).unwrap();
            assert_eq!(of_key(&key), [expected], "{key:?}");
        }

        assert!(of_key(&Keystroke::parse("f13").unwrap()).is_empty());
    }

    #[test]
    fn a_typed_character_counts_more_than_its_key() {
        let typed = |text: &str| Keystroke {
            key_char: Some(text.to_owned()),
            ..Keystroke::parse("2").unwrap()
        };
        assert_eq!(of_key(&typed("@")), [0x40]);
        assert_eq!(of_key(&typed("é")), [0xe9]);
        assert_eq!(of_key(&typed("€")), [0x0100_20ac]);
    }
}

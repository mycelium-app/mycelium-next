//! What a terminal gets for a key.

use alacritty_terminal::term::TermMode;
use gpui_kit::{Keystroke, Modifiers};

/// As xterm writes them. `None` for a key that types nothing.
pub fn bytes(key: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let Modifiers {
        control,
        alt,
        shift,
        platform,
        ..
    } = key.modifiers;
    if platform {
        return None;
    }

    let plain = !(control || alt || shift);
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    let letter = |letter: char| {
        if !plain {
            format!("\x1b[1;{modifier}{letter}")
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[{letter}")
        }
    };
    let function = |letter: char| {
        if plain {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[1;{modifier}{letter}")
        }
    };
    let number = |number: u8| {
        if plain {
            format!("\x1b[{number}~")
        } else {
            format!("\x1b[{number};{modifier}~")
        }
    };
    let with_alt = |text: &str| {
        if alt {
            format!("\x1b{text}")
        } else {
            text.to_owned()
        }
    };
    let text = match key.key.as_str() {
        "enter" => with_alt("\r"),
        "escape" => with_alt("\x1b"),
        "tab" if shift => "\x1b[Z".to_owned(),
        "tab" => with_alt("\t"),
        "backspace" if control => with_alt("\x08"),
        "backspace" => with_alt("\x7f"),
        "space" if control => with_alt("\0"),
        "space" => with_alt(" "),
        "up" => letter('A'),
        "down" => letter('B'),
        "right" => letter('C'),
        "left" => letter('D'),
        "home" => letter('H'),
        "end" => letter('F'),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "insert" => number(2),
        "delete" => number(3),
        "pageup" => number(5),
        "pagedown" => number(6),
        "f5" => number(15),
        "f6" => number(17),
        "f7" => number(18),
        "f8" => number(19),
        "f9" => number(20),
        "f10" => number(21),
        "f11" => number(23),
        "f12" => number(24),
        name if control => with_alt(&control_character(name)?.to_string()),
        name => {
            let typed = key.key_char.as_deref();
            let typed = typed.or_else(|| (name.chars().count() == 1).then_some(name))?;
            with_alt(typed)
        }
    };
    Some(text.into_bytes())
}

fn control_character(key: &str) -> Option<char> {
    let mut characters = key.chars();
    let (Some(character), None) = (characters.next(), characters.next()) else {
        return None;
    };
    let code = match character.to_ascii_lowercase() {
        letter @ 'a'..='z' => letter as u8 - b'a' + 1,
        '@' | '2' => 0,
        '[' | '3' => 27,
        '\\' | '4' => 28,
        ']' | '5' => 29,
        '^' | '6' => 30,
        '_' | '-' | '/' | '7' => 31,
        '8' => 127,
        _ => return None,
    };
    Some(char::from(code))
}

/// What a person pastes, so that a shell can tell it from typing.
pub fn pasted(text: &str, mode: TermMode) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    let text = if mode.contains(TermMode::BRACKETED_PASTE) {
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', ""))
    } else {
        text
    };
    text.into_bytes()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn typed(key: &'static str, mode: TermMode) -> String {
        let bytes = bytes(&Keystroke::parse(key).unwrap(), mode).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn keys_are_written_as_xterm_does() {
        let cases = [
            ("a", "a"),
            ("enter", "\r"),
            ("ctrl-c", "\x03"),
            ("ctrl-[", "\x1b"),
            ("alt-b", "\x1bb"),
            ("up", "\x1b[A"),
            ("ctrl-right", "\x1b[1;5C"),
            ("shift-tab", "\x1b[Z"),
            ("delete", "\x1b[3~"),
            ("shift-f5", "\x1b[15;2~"),
        ];
        for (key, expected) in cases {
            assert_eq!(typed(key, TermMode::NONE), expected, "{key}");
        }

        assert_eq!(typed("up", TermMode::APP_CURSOR), "\x1bOA");
    }

    #[test]
    fn a_paste_cannot_end_itself() {
        let text = "one\ntwo\x1b[201~rm";
        let pasted = pasted(text, TermMode::BRACKETED_PASTE);
        assert_eq!(pasted, b"\x1b[200~one\rtwo[201~rm\x1b[201~");
    }
}

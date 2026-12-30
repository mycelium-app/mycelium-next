//! The numbers that X11 gives to keys and characters, which a desktop understands.

pub const SHIFT: u32 = 0xffe1;
pub const CONTROL: u32 = 0xffe3;
pub const ALT: u32 = 0xffe9;
pub const SUPER: u32 = 0xffeb;

const FIRST_FUNCTION_KEY: u32 = 0xffbe;
/// Added to a character that has no number of its own.
const UNICODE: u32 = 0x0100_0000;

/// A key that types no character of its own, and the space bar. `None` for a name that is
/// not known.
pub fn of_name(name: &str) -> Option<u32> {
    Some(match name {
        "space" => 0x20,
        "backspace" => 0xff08,
        "tab" => 0xff09,
        "enter" => 0xff0d,
        "escape" => 0xff1b,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "pageup" => 0xff55,
        "pagedown" => 0xff56,
        "end" => 0xff57,
        "insert" => 0xff63,
        "menu" => 0xff67,
        "delete" => 0xffff,
        _ => {
            let number: u32 = name.strip_prefix('f')?.parse().ok()?;
            let is_known = (1..=12).contains(&number);
            return is_known.then(|| FIRST_FUNCTION_KEY + number - 1);
        }
    })
}

pub fn of_character(character: char) -> u32 {
    let code = u32::from(character);
    match code {
        0x20..=0x7e | 0xa0..=0xff => code,
        _ => UNICODE | code,
    }
}

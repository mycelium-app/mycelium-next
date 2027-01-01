use gpui_kit::{Hsla, Rgba, hsla, rgb};

use crate::choice::Accent;

/// The colours of the boards, in one theme and accent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub background: Hsla,
    /// A sidebar, and the title bar.
    pub side: Hsla,
    /// A list between the sidebar and the page.
    pub list: Hsla,
    /// A control, a card or a box on the background.
    pub raised: Hsla,
    pub hover: Hsla,
    pub line: Hsla,
    pub text: Hsla,
    /// Text a little quieter than `text`, such as the titles in a list.
    pub soft: Hsla,
    pub muted: Hsla,
    /// The line of an input or an empty checkbox.
    pub control: Hsla,
    /// An empty checkbox that has no line, on a phone.
    pub empty_checkbox: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub on_accent: Hsla,
    /// What is selected, and the person's own message bubbles.
    pub selected: Hsla,
    pub bad: Hsla,
    pub warning: Hsla,
    pub good: Hsla,
    pub danger: Hsla,
    pub danger_hover: Hsla,
    pub on_danger: Hsla,
    pub dialog: Hsla,
    pub dialog_button: Hsla,
    pub dialog_button_hover: Hsla,
    /// The track of a group of choices in a dialog.
    pub dialog_track: Hsla,
    pub menu: Hsla,
    pub menu_hover: Hsla,
    /// A name in a card.
    pub chip: Hsla,
    /// The empty part of a progress bar.
    pub bar: Hsla,
    pub switch_off: Hsla,
    /// The part of a scrollbar that moves.
    pub scrollbar: Hsla,
    pub banner: Hsla,
    pub on_banner: Hsla,
    pub code: Hsla,
    pub shadow: Hsla,
    /// What covers the window behind a dialog.
    pub scrim: Hsla,
    pub syntax: Syntax,
}

/// The colours of code. Everything else in it is `Palette::text`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Syntax {
    pub keyword: Hsla,
    pub kind: Hsla,
    pub function: Hsla,
    pub number: Hsla,
}

struct Tints {
    accent: Hsla,
    hover: Hsla,
    on: Hsla,
    selected: Hsla,
}

const READABLE: f32 = 4.5;

impl Palette {
    /// `system` is the accent colour of the desktop, if it has one.
    pub fn new(dark: bool, accent: Accent, system: Option<Hsla>) -> Self {
        let plain = if dark { Self::dark() } else { Self::light() };
        let tints = match (accent, dark, system) {
            (Accent::Blue, true, _) => Tints::board(0xa9c4ff, 0xc0d4ff, 0x0f1a33, 0x28324a),
            (Accent::Blue, false, _) => Tints::board(0x2f5bc4, 0x244aa5, 0xffffff, 0xd5e1fb),
            (Accent::Green, true, _) => Tints::board(0x7ccba0, 0x98dcb7, 0x062414, 0x234335),
            (Accent::System, _, Some(system)) => Tints::readable(system, &plain),
            (accent, dark, _) => Tints::around(named(accent, dark), &plain),
        };
        Self {
            accent: tints.accent,
            accent_hover: tints.hover,
            on_accent: tints.on,
            selected: tints.selected,
            ..plain
        }
    }

    fn dark() -> Self {
        Self {
            dark: true,
            background: hex(0x17181c),
            side: hex(0x101114),
            list: hex(0x131418),
            raised: hex(0x24262c),
            hover: hex(0x2c2f36),
            line: hex(0x2b2d34),
            text: hex(0xecedf0),
            soft: hex(0xcdd0d8),
            muted: hex(0xa3a7b1),
            control: hex(0x858a95),
            empty_checkbox: hex(0x747985),
            accent: hex(0xa9c4ff),
            accent_hover: hex(0xc0d4ff),
            on_accent: hex(0x0f1a33),
            selected: hex(0x28324a),
            bad: hex(0xffa79c),
            warning: hex(0xf2c76a),
            good: hex(0x8ed8ac),
            danger: hex(0x5c2520),
            danger_hover: hex(0x74302a),
            on_danger: hex(0xffe3df),
            dialog: hex(0x202227),
            dialog_button: hex(0x363a43),
            dialog_button_hover: hex(0x424751),
            dialog_track: hex(0x2c2f36),
            menu: hex(0x2c2f36),
            menu_hover: hex(0x393d46),
            chip: hex(0x31343c),
            bar: hex(0x3a3d46),
            switch_off: hex(0x5b606b),
            scrollbar: hex(0x4a4e58),
            banner: hex(0x4a3410),
            on_banner: hex(0xffe9bf),
            code: hex(0x0f1013),
            shadow: hex(0x000000).opacity(0.73),
            scrim: hex(0x000000).opacity(0.4),
            syntax: Syntax {
                keyword: hex(0xc5a9ff),
                kind: hex(0x8fd3e8),
                function: hex(0xa9c4ff),
                number: hex(0xf2b98a),
            },
        }
    }

    fn light() -> Self {
        Self {
            dark: false,
            background: hex(0xfafafb),
            side: hex(0xeff0f3),
            list: hex(0xf4f5f7),
            raised: hex(0xeceef2),
            hover: hex(0xe1e4ea),
            line: hex(0xdcdfe6),
            text: hex(0x1a1c21),
            soft: hex(0x3a3e47),
            muted: hex(0x5a5f6b),
            control: hex(0x7a7f8b),
            empty_checkbox: hex(0x7f8490),
            accent: hex(0x2f5bc4),
            accent_hover: hex(0x244aa5),
            on_accent: hex(0xffffff),
            selected: hex(0xd5e1fb),
            bad: hex(0xb3261e),
            warning: hex(0x8a5a00),
            good: hex(0x1a6b3d),
            danger: hex(0xb3261e),
            danger_hover: hex(0x8f1d17),
            on_danger: hex(0xffffff),
            dialog: hex(0xffffff),
            dialog_button: hex(0xe6e9f0),
            dialog_button_hover: hex(0xd9dde6),
            dialog_track: hex(0xeceef2),
            menu: hex(0xffffff),
            menu_hover: hex(0xe6e9f0),
            chip: hex(0xffffff),
            bar: hex(0xd5d8e0),
            switch_off: hex(0x7a7f8b),
            scrollbar: hex(0xb4b8c2),
            banner: hex(0xfdeec8),
            on_banner: hex(0x553800),
            code: hex(0xf0f1f5),
            shadow: hex(0x1a1c21).opacity(0.2),
            scrim: hex(0x1a1c21).opacity(0.4),
            syntax: Syntax {
                keyword: hex(0x7a35c0),
                kind: hex(0x0b6a80),
                function: hex(0x2450b8),
                number: hex(0xa04a12),
            },
        }
    }
}

impl Tints {
    fn board(accent: u32, hover: u32, on: u32, selected: u32) -> Self {
        Self {
            accent: hex(accent),
            hover: hex(hover),
            on: hex(on),
            selected: hex(selected),
        }
    }

    fn around(accent: Hsla, plain: &Palette) -> Self {
        let Hsla { h, s, l, .. } = accent;

        if plain.dark {
            return Self {
                accent,
                hover: hsla(h, s, (l + 0.06).min(1.), 1.),
                on: hsla(h, s.min(0.55), 0.1, 1.),
                selected: behind_words(hsla(h, s.min(0.3), 0.235, 1.), plain),
            };
        }

        let hover = if l > 0.2 { l - 0.08 } else { l + 0.12 };
        Self {
            accent,
            hover: hsla(h, s, hover, 1.),
            on: hex(0xffffff),
            selected: behind_words(hsla(h, s.min(0.8), 0.86, 1.), plain),
        }
    }

    /// The desktop's colour, made lighter or darker until it can be read.
    fn readable(system: Hsla, plain: &Palette) -> Self {
        let step = if plain.dark { 0.01 } else { -0.01 };
        let mut tints = Self::around(system, plain);

        while !tints.can_be_read(plain) && (0.0..=1.0).contains(&(tints.accent.l + step)) {
            let accent = hsla(system.h, system.s, tints.accent.l + step, 1.);
            tints = Self::around(accent, plain);
        }

        tints
    }

    fn can_be_read(&self, plain: &Palette) -> bool {
        let behind = [
            plain.background,
            plain.hover,
            plain.menu_hover,
            self.selected,
        ];
        behind
            .into_iter()
            .chain([self.on])
            .all(|other| contrast(self.accent, other) >= READABLE)
            && contrast(self.hover, self.on) >= READABLE
    }
}

/// The first colour from here towards the background that every word can be
/// read on.
fn behind_words(mut colour: Hsla, plain: &Palette) -> Hsla {
    let step = if plain.dark { -0.005 } else { 0.005 };
    let words = [plain.muted, plain.bad, plain.warning, plain.good];

    while words.iter().any(|word| contrast(*word, colour) < READABLE)
        && (0.0..=1.0).contains(&(colour.l + step))
    {
        colour.l += step;
    }

    colour
}

fn named(accent: Accent, dark: bool) -> Hsla {
    let (on_dark, on_light) = match accent {
        Accent::System | Accent::Neutral => (0xe6e6e6, 0x171717),
        Accent::Blue => (0xa9c4ff, 0x2f5bc4),
        Accent::Violet => (0xb9a3f2, 0x5b3fb0),
        Accent::Amber => (0xe6bc6c, 0x7a5000),
        Accent::Rose => (0xee93ae, 0xa32f57),
        Accent::Green => (0x7ccba0, 0x1b6a44),
    };
    hex(if dark { on_dark } else { on_light })
}

fn hex(colour: u32) -> Hsla {
    rgb(colour).into()
}

pub(crate) fn contrast(one: Hsla, other: Hsla) -> f32 {
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

fn luminance(colour: Hsla) -> f32 {
    let Rgba { r, g, b, .. } = colour.into();
    let linear = |part: f32| {
        if part <= 0.04045 {
            part / 12.92
        } else {
            ((part + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

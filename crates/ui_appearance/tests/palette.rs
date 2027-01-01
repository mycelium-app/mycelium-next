#![allow(clippy::unwrap_used)]

use std::collections::HashSet;

use gpui_kit::{Hsla, Rgba, rgb};
use ui_appearance::{
    AGENT_PICTURE, Accent, Palette, agent_colours, agent_picture, provider_colour,
};

fn contrast(one: Hsla, other: Hsla) -> f32 {
    let luminance = |colour: Hsla| {
        let Rgba { r, g, b, .. } = colour.into();
        let [r, g, b] = [r, g, b].map(|part| {
            if part <= 0.04045 {
                part / 12.92
            } else {
                ((part + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (one, other) = (luminance(one), luminance(other));
    (one.max(other) + 0.05) / (one.min(other) + 0.05)
}

fn unreadable(name: &str, colours: &Palette) -> Vec<String> {
    let surfaces = [
        ("background", colours.background),
        ("side", colours.side),
        ("list", colours.list),
        ("raised", colours.raised),
        ("hover", colours.hover),
        ("dialog", colours.dialog),
        ("dialog_track", colours.dialog_track),
        ("menu", colours.menu),
        ("menu_hover", colours.menu_hover),
        ("chip", colours.chip),
        ("selected", colours.selected),
        ("code", colours.code),
    ];
    let words = [
        ("text", colours.text),
        ("soft", colours.soft),
        ("muted", colours.muted),
        ("accent", colours.accent),
        ("bad", colours.bad),
        ("warning", colours.warning),
        ("good", colours.good),
    ];
    let code = [
        ("keyword", colours.syntax.keyword),
        ("kind", colours.syntax.kind),
        ("function", colours.syntax.function),
        ("number", colours.syntax.number),
    ];
    let mut pairs = vec![
        ("on_accent", colours.on_accent, "accent", colours.accent),
        (
            "on_accent",
            colours.on_accent,
            "accent_hover",
            colours.accent_hover,
        ),
        ("on_danger", colours.on_danger, "danger", colours.danger),
        (
            "on_danger",
            colours.on_danger,
            "danger_hover",
            colours.danger_hover,
        ),
        ("background", colours.background, "bad", colours.bad),
        ("background", colours.background, "warning", colours.warning),
        ("background", colours.background, "good", colours.good),
        ("on_banner", colours.on_banner, "banner", colours.banner),
        ("text", colours.text, "dialog_button", colours.dialog_button),
        (
            "text",
            colours.text,
            "dialog_button_hover",
            colours.dialog_button_hover,
        ),
    ];
    pairs.extend(surfaces.iter().flat_map(|(under, surface)| {
        words
            .iter()
            .map(move |(word, colour)| (*word, *colour, *under, *surface))
    }));
    pairs.extend(code.map(|(word, colour)| (word, colour, "code", colours.code)));
    pairs
        .into_iter()
        .map(|(word, colour, under, surface)| (word, under, contrast(colour, surface)))
        .filter(|(_, _, contrast)| *contrast < 4.5)
        .map(|(word, under, contrast)| format!("{name}: {word} on {under} is {contrast:.2}"))
        .collect()
}

#[test]
fn every_accent_can_be_read_in_both_themes() {
    let mut found = Vec::new();

    for dark in [true, false] {
        for accent in Accent::ALL {
            let name = format!("{}, dark {dark}", accent.label());
            found.extend(unreadable(&name, &Palette::new(dark, *accent, None)));
        }
    }

    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn any_accent_of_the_desktop_can_be_read_in_both_themes() {
    let mut found = Vec::new();

    for dark in [true, false] {
        for colour in [
            0x000000, 0xffffff, 0x808080, 0xff0000, 0x00ff00, 0x0000ff, 0xffff00, 0x3584e4,
            0xe66100, 0x9141ac, 0x00ffff, 0xff00ff,
        ] {
            let palette = Palette::new(dark, Accent::System, Some(rgb(colour).into()));
            found.extend(unreadable(&format!("{colour:06x}, dark {dark}"), &palette));
        }
    }

    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn the_blue_and_green_accents_are_those_of_the_boards() {
    let hex = |colour: Hsla| {
        let Rgba { r, g, b, .. } = colour.into();
        let [r, g, b] = [r, g, b].map(|part| (part * 255.).round() as u32);
        r << 16 | g << 8 | b
    };
    let of = |dark, accent| {
        let palette = Palette::new(dark, accent, None);
        [palette.accent, palette.on_accent, palette.selected].map(hex)
    };

    assert_eq!(of(true, Accent::Blue), [0xa9c4ff, 0x0f1a33, 0x28324a]);
    assert_eq!(of(false, Accent::Blue), [0x2f5bc4, 0xffffff, 0xd5e1fb]);
    assert_eq!(of(true, Accent::Green), [0x7ccba0, 0x062414, 0x234335]);
}

#[test]
fn the_edges_of_controls_can_be_seen() {
    for dark in [true, false] {
        for accent in Accent::ALL {
            let colours = Palette::new(dark, *accent, None);
            let checkbox = contrast(colours.empty_checkbox, colours.background);
            assert!(checkbox >= 3., "dark {dark}");

            for under in [colours.background, colours.raised, colours.dialog] {
                assert!(contrast(colours.control, under) >= 3., "dark {dark}");
                assert!(
                    contrast(colours.accent, under) >= 3.,
                    "{accent:?}, dark {dark}"
                );
            }
        }
    }
}

const AGENTS: [&str; 4] = ["claude", "codex", "opencode", "vibe"];

#[test]
fn every_agent_and_openrouter_can_be_told_apart_from_what_is_behind_them() {
    let mut found = Vec::new();

    for dark in [true, false] {
        for accent in Accent::ALL {
            let colours = Palette::new(dark, *accent, None);
            let name = format!("{}, dark {dark}", accent.label());
            let surfaces = [
                ("background", colours.background),
                ("side", colours.side),
                ("list", colours.list),
                ("raised", colours.raised),
                ("hover", colours.hover),
                ("dialog", colours.dialog),
                ("dialog_button", colours.dialog_button),
                ("dialog_button_hover", colours.dialog_button_hover),
                ("menu", colours.menu),
                ("menu_hover", colours.menu_hover),
                ("chip", colours.chip),
                ("selected", colours.selected),
            ];
            let openrouter = provider_colour(Some("openrouter"), &colours).unwrap();
            let agents = AGENTS.map(|agent| (agent, agent_colours(agent, &colours).0));

            for (mark, colour) in agents.into_iter().chain([("openrouter", openrouter)]) {
                for (under, surface) in surfaces {
                    let contrast = contrast(colour, surface);
                    if contrast < 3. {
                        found.push(format!("{name}: {mark} on {under} is {contrast:.2}"));
                    }
                }
            }

            for agent in AGENTS {
                let (front, behind) = agent_colours(agent, &colours);
                let contrast = contrast(front, behind);
                if contrast < 4.5 {
                    found.push(format!("{name}: the name of {agent} is {contrast:.2}"));
                }
            }
        }
    }

    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn every_agent_has_a_picture_of_its_own_and_an_unknown_one_the_general_picture() {
    let pictures: HashSet<_> = AGENTS.into_iter().map(agent_picture).collect();

    assert_eq!(pictures.len(), AGENTS.len());
    assert!(!pictures.contains(AGENT_PICTURE));
    assert_eq!(agent_picture("atlas"), AGENT_PICTURE);
}

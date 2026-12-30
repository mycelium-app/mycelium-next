//! The pictures and colours of agents and providers.

use gpui_kit::{App, Hsla, Styled, component::Icon, rgb};

use crate::{palette::Palette, theme::palette};

/// The picture of an agent that is not known, and of all agents together.
pub const AGENT_PICTURE: &[u8] = include_bytes!("../icons/agent.svg");

/// The mark of the agent's maker, or [`AGENT_PICTURE`].
pub fn agent_picture(id: &str) -> &'static [u8] {
    match id {
        "claude" => include_bytes!("../icons/claude.svg"),
        "codex" => include_bytes!("../icons/codex.svg"),
        "opencode" => include_bytes!("../icons/opencode.svg"),
        "vibe" => include_bytes!("../icons/vibe.svg"),
        _ => AGENT_PICTURE,
    }
}

/// The picture of the agent in its colour.
pub fn agent_icon(id: &str, cx: &App) -> Icon {
    let (colour, _) = agent_colours(id, palette(cx));
    Icon::default().data(agent_picture(id)).text_color(colour)
}

/// The colour of an agent, and the one behind its name in a title.
pub fn agent_colours(id: &str, colours: &Palette) -> (Hsla, Hsla) {
    let pair = |on_dark: [u32; 2], on_light: [u32; 2]| {
        let [front, behind] = if colours.dark { on_dark } else { on_light };
        (rgb(front).into(), rgb(behind).into())
    };
    match id {
        "claude" => pair([0xf09a7a, 0x43291f], [0xa8481f, 0xfbe6dc]),
        "vibe" => pair([0xffa45c, 0x452e18], [0x9a4a00, 0xfbe8d2]),
        _ => (colours.text, colours.dialog_button),
    }
}

/// The mark of the provider in its colour, or a general one.
pub fn provider_icon(id: Option<&str>, cx: &App) -> Icon {
    let picture: &[u8] = match id {
        Some("openrouter") => include_bytes!("../icons/openrouter.svg"),
        Some("subq") => include_bytes!("../icons/key.svg"),
        _ => include_bytes!("../icons/cloud.svg"),
    };
    let icon = Icon::default().data(picture);
    match provider_colour(id, palette(cx)) {
        Some(colour) => icon.text_color(colour),
        None => icon,
    }
}

/// `None` if the provider's picture has the colour of the text around it.
pub fn provider_colour(id: Option<&str>, colours: &Palette) -> Option<Hsla> {
    let openrouter = if colours.dark { 0xc3c6ff } else { 0x4c50b8 };
    (id == Some("openrouter")).then(|| rgb(openrouter).into())
}

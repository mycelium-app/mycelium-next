//! The pictures of the design.

use gpui_kit::{App, Hsla, Styled, component::Icon, rgb};
use runtime_protocol::id::HarnessId;

use ui_appearance::palette;

pub const ACCOUNTS: &[u8] = include_bytes!("../icons/accounts.svg");
pub const ADD: &[u8] = include_bytes!("../icons/add.svg");
pub const APPEARANCE: &[u8] = include_bytes!("../icons/appearance.svg");
pub const BACK: &[u8] = include_bytes!("../icons/back.svg");
pub const BACKUP: &[u8] = include_bytes!("../icons/backup.svg");
pub const CHECK: &[u8] = include_bytes!("../icons/check.svg");
pub const CLAUDE: &[u8] = include_bytes!("../icons/claude.svg");
pub const CLOSE: &[u8] = include_bytes!("../icons/close.svg");
pub const CLOUD: &[u8] = include_bytes!("../icons/cloud.svg");
pub const CODEX: &[u8] = include_bytes!("../icons/codex.svg");
pub const COPY: &[u8] = include_bytes!("../icons/copy.svg");
pub const DOWN: &[u8] = include_bytes!("../icons/down.svg");
pub const EDIT: &[u8] = include_bytes!("../icons/edit.svg");
pub const GRIP: &[u8] = include_bytes!("../icons/grip.svg");
pub const GROUPS: &[u8] = include_bytes!("../icons/groups.svg");
pub const HARNESSES: &[u8] = include_bytes!("../icons/harnesses.svg");
pub const KEY: &[u8] = include_bytes!("../icons/key.svg");
pub const MACHINE: &[u8] = include_bytes!("../icons/machine.svg");
pub const MCP: &[u8] = include_bytes!("../icons/mcp.svg");
pub const MORE: &[u8] = include_bytes!("../icons/more.svg");
pub const MYCELIUM: &[u8] = include_bytes!("../icons/mycelium.svg");
pub const NETWORK: &[u8] = include_bytes!("../icons/network.svg");
pub const OFFLINE: &[u8] = include_bytes!("../icons/offline.svg");
pub const OPEN: &[u8] = include_bytes!("../icons/open.svg");
pub const OPENCODE: &[u8] = include_bytes!("../icons/opencode.svg");
pub const OPENROUTER: &[u8] = include_bytes!("../icons/openrouter.svg");
pub const POLICIES: &[u8] = include_bytes!("../icons/policies.svg");
pub const REFRESH: &[u8] = include_bytes!("../icons/refresh.svg");
pub const RIGHT: &[u8] = include_bytes!("../icons/right.svg");
pub const ROUTES: &[u8] = include_bytes!("../icons/routes.svg");
pub const SEARCH: &[u8] = include_bytes!("../icons/search.svg");
pub const SHARE: &[u8] = include_bytes!("../icons/share.svg");
pub const SPEECH: &[u8] = include_bytes!("../icons/speech.svg");
pub const TERMINAL: &[u8] = include_bytes!("../icons/terminal.svg");
pub const UP: &[u8] = include_bytes!("../icons/up.svg");
pub const VIBE: &[u8] = include_bytes!("../icons/vibe.svg");
pub const WARNING: &[u8] = include_bytes!("../icons/warning.svg");

pub fn icon(picture: &[u8]) -> Icon {
    Icon::default().data(picture)
}

/// The mark of the agent's maker in its colour, or a general one.
pub fn of_harness(harness: &HarnessId, cx: &App) -> Icon {
    let picture = match harness.as_str() {
        "claude" => CLAUDE,
        "codex" => CODEX,
        "opencode" => OPENCODE,
        "vibe" => VIBE,
        _ => HARNESSES,
    };
    icon(picture).text_color(harness_colours(harness, cx).0)
}

/// The colour of a harness, and the one behind its name in a title.
pub fn harness_colours(harness: &HarnessId, cx: &App) -> (Hsla, Hsla) {
    let colours = palette(cx);
    let pair = |on_dark: [u32; 2], on_light: [u32; 2]| {
        let [front, behind] = if colours.dark { on_dark } else { on_light };
        (rgb(front).into(), rgb(behind).into())
    };
    match harness.as_str() {
        "claude" => pair([0xf09a7a, 0x43291f], [0xa8481f, 0xfbe6dc]),
        "vibe" => pair([0xffa45c, 0x452e18], [0x9a4a00, 0xfbe8d2]),
        _ => (colours.text, colours.dialog_button),
    }
}

/// The mark of the provider at this address in its colour, or a general one.
pub fn of_provider(address: &str, cx: &App) -> Icon {
    if address.contains("//openrouter.ai/") {
        icon(OPENROUTER).text_color(either(palette(cx).dark, 0xc3c6ff, 0x4c50b8))
    } else {
        icon(CLOUD)
    }
}

fn either(is_dark: bool, on_dark: u32, on_light: u32) -> Hsla {
    rgb(if is_dark { on_dark } else { on_light }).into()
}

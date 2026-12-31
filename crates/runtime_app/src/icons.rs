//! The pictures of the design.

use gpui_kit::{App, component::Icon};
use runtime_protocol::providers;

use ui_appearance::provider_icon;

pub const ACCOUNTS: &[u8] = include_bytes!("../icons/accounts.svg");
pub const ADD: &[u8] = include_bytes!("../icons/add.svg");
pub const APPEARANCE: &[u8] = include_bytes!("../icons/appearance.svg");
pub const BACK: &[u8] = include_bytes!("../icons/back.svg");
pub const BACKUP: &[u8] = include_bytes!("../icons/backup.svg");
pub const CHECK: &[u8] = include_bytes!("../icons/check.svg");
pub const CLOSE: &[u8] = include_bytes!("../icons/close.svg");
pub const COPY: &[u8] = include_bytes!("../icons/copy.svg");
pub const DOWN: &[u8] = include_bytes!("../icons/down.svg");
pub const EDIT: &[u8] = include_bytes!("../icons/edit.svg");
pub const GRIP: &[u8] = include_bytes!("../icons/grip.svg");
pub const GROUPS: &[u8] = include_bytes!("../icons/groups.svg");
pub const HARNESSES: &[u8] = ui_appearance::AGENT_PICTURE;
pub const IMPORT: &[u8] = include_bytes!("../icons/import.svg");
pub const KEY: &[u8] = include_bytes!("../icons/key.svg");
pub const MACHINE: &[u8] = include_bytes!("../icons/machine.svg");
pub const MCP: &[u8] = include_bytes!("../icons/mcp.svg");
pub const MORE: &[u8] = include_bytes!("../icons/more.svg");
pub const MYCELIUM: &[u8] = include_bytes!("../icons/mycelium.svg");
pub const NETWORK: &[u8] = include_bytes!("../icons/network.svg");
pub const NOTIFICATIONS: &[u8] = include_bytes!("../icons/notifications.svg");
pub const OFFLINE: &[u8] = include_bytes!("../icons/offline.svg");
pub const OPEN: &[u8] = include_bytes!("../icons/open.svg");
pub const POLICIES: &[u8] = include_bytes!("../icons/policies.svg");
pub const REFRESH: &[u8] = include_bytes!("../icons/refresh.svg");
pub const REMOVE: &[u8] = include_bytes!("../icons/remove.svg");
pub const RIGHT: &[u8] = include_bytes!("../icons/right.svg");
pub const ROUTES: &[u8] = include_bytes!("../icons/routes.svg");
pub const SEARCH: &[u8] = include_bytes!("../icons/search.svg");
pub const SERVER: &[u8] = include_bytes!("../icons/server.svg");
pub const SHARE: &[u8] = include_bytes!("../icons/share.svg");
pub const SOUND: &[u8] = include_bytes!("../icons/sound.svg");
pub const SPEECH: &[u8] = include_bytes!("../icons/speech.svg");
pub const TERMINAL: &[u8] = include_bytes!("../icons/terminal.svg");
pub const TOOLS: &[u8] = include_bytes!("../icons/tools.svg");
pub const UP: &[u8] = include_bytes!("../icons/up.svg");
pub const WARNING: &[u8] = include_bytes!("../icons/warning.svg");

/// All that a path of a picture may be made of.
const PATH_CHARACTERS: &str = "MmZzLlHhVvCcSsQqTtAa0123456789-., ";
const MOST_PATHS: usize = 16;
/// In characters, for one picture.
const LONGEST_PATHS: usize = 2000;

pub fn icon(picture: &[u8]) -> Icon {
    Icon::default().data(picture)
}

/// The picture that another server describes by its paths, or a plain one if it is not
/// made of paths alone. Drawn as ours are: 24 by 24, in the colour of the text.
pub fn from_paths(paths: &[String]) -> Vec<u8> {
    let is_path = |path: &String| {
        let mut characters = path.trim_start().chars();
        let starts = matches!(characters.next(), Some('M' | 'm'));
        starts && characters.all(|it| PATH_CHARACTERS.contains(it))
    };
    let length: usize = paths.iter().map(|path| path.chars().count()).sum();
    if paths.is_empty()
        || paths.len() > MOST_PATHS
        || length > LONGEST_PATHS
        || !paths.iter().all(is_path)
    {
        return SERVER.to_vec();
    }

    let paths: String = paths
        .iter()
        .map(|it| format!(r#"<path d="{it}"/>"#))
        .collect();
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.800" stroke-linecap="round" stroke-linejoin="round">{paths}</svg>"#
    )
    .into_bytes()
}

/// The mark of the provider at this address in its colour, or a general one.
pub fn of_address(address: &str, cx: &App) -> Icon {
    let provider = providers::with_address(address);
    provider_icon(provider.map(|provider| provider.id), cx)
}

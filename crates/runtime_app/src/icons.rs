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
pub const MACHINE: &[u8] = include_bytes!("../icons/machine.svg");
pub const MCP: &[u8] = include_bytes!("../icons/mcp.svg");
pub const MORE: &[u8] = include_bytes!("../icons/more.svg");
pub const MYCELIUM: &[u8] = include_bytes!("../icons/mycelium.svg");
pub const NETWORK: &[u8] = include_bytes!("../icons/network.svg");
pub const OFFLINE: &[u8] = include_bytes!("../icons/offline.svg");
pub const OPEN: &[u8] = include_bytes!("../icons/open.svg");
pub const POLICIES: &[u8] = include_bytes!("../icons/policies.svg");
pub const REFRESH: &[u8] = include_bytes!("../icons/refresh.svg");
pub const RIGHT: &[u8] = include_bytes!("../icons/right.svg");
pub const ROUTES: &[u8] = include_bytes!("../icons/routes.svg");
pub const SEARCH: &[u8] = include_bytes!("../icons/search.svg");
pub const SHARE: &[u8] = include_bytes!("../icons/share.svg");
pub const SPEECH: &[u8] = include_bytes!("../icons/speech.svg");
pub const TERMINAL: &[u8] = include_bytes!("../icons/terminal.svg");
pub const UP: &[u8] = include_bytes!("../icons/up.svg");
pub const WARNING: &[u8] = include_bytes!("../icons/warning.svg");

pub fn icon(picture: &[u8]) -> Icon {
    Icon::default().data(picture)
}

/// The mark of the provider at this address in its colour, or a general one.
pub fn of_address(address: &str, cx: &App) -> Icon {
    let provider = providers::with_address(address);
    provider_icon(provider.map(|provider| provider.id), cx)
}

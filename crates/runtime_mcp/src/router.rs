//! The accounts that a router offers, and whose each known ID is.

use std::collections::BTreeMap;

use runtime_protocol::{
    id::{McpServerId, Timestamp},
    mcp::{AccountState, McpServer, ServerKind},
};
use serde_json::Value;
use tokio::sync::watch;

const LONGEST_TEXT: usize = 100;
const MOST_ICON_PATHS: usize = 16;
const LONGEST_ICON: usize = 2000;

/// An account as a tool of its router describes it. Every text is untrusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: McpServerId,
    pub name: String,
    pub service: String,
    /// Empty without an icon that can be drawn.
    pub icon: Vec<String>,
    pub state: AccountState,
    pub expires_at: Option<Timestamp>,
}

impl Account {
    /// The account that a tool names, and the tool's name within that account.
    pub fn read(named: &Value) -> Result<(Self, String), String> {
        let id = named["id"].as_str().and_then(|id| id.parse().ok());
        let id = id.ok_or("its account has no usable ID")?;
        let line = |member: &str| {
            let text = named[member].as_str().filter(|text| is_one_line(text));
            let text = text.map(str::to_owned);
            text.ok_or_else(|| format!("its account has no usable {member}"))
        };
        let name = line("name")?;
        let service = line("service")?;
        let tool = named["tool"].as_str().filter(|tool| !tool.is_empty());
        let tool = tool.ok_or("its account does not name the tool")?;
        let state = match named["state"].as_str() {
            Some("connected") => AccountState::Connected,
            Some(_) => AccountState::NeedsLogin,
            None => return Err("its account has no state".to_owned()),
        };
        let account = Self {
            id,
            name,
            service,
            icon: read_icon(&named["icon"]).unwrap_or_default(),
            state,
            expires_at: named["expires_at"].as_u64().map(Timestamp),
        };

        Ok((account, tool.to_owned()))
    }
}

fn is_one_line(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= LONGEST_TEXT
        && !text.chars().any(char::is_control)
}

/// `None` unless every path only draws lines, and all of them are short.
fn read_icon(icon: &Value) -> Option<Vec<String>> {
    let paths = icon["paths"].as_array()?;
    if paths.len() > MOST_ICON_PATHS {
        return None;
    }

    let draws_lines = |character: char| {
        "MmZzLlHhVvCcSsQqTtAaEe ,.+-".contains(character) || character.is_ascii_digit()
    };
    let read = |path: &Value| {
        let path = path.as_str()?;
        let is_usable = path.starts_with(['M', 'm']) && path.chars().all(draws_lines);
        is_usable.then(|| path.to_owned())
    };
    let paths: Vec<String> = paths.iter().map(read).collect::<Option<_>>()?;
    let length: usize = paths.iter().map(String::len).sum();
    (length <= LONGEST_ICON).then_some(paths)
}

/// The server that each known ID belongs to.
pub type OwnedIds = BTreeMap<McpServerId, McpServerId>;

/// Whose each known ID is, as the newest list of servers says. What a router offers
/// at the moment never changes it.
#[derive(Default)]
pub struct Owners(watch::Sender<OwnedIds>);

impl Owners {
    /// A server's own ID is its own. An account belongs to the router that the ledger
    /// has it for, the one with the smallest ID if there are several.
    pub fn set(&self, servers: &[McpServer]) {
        let mut owners = OwnedIds::new();
        for server in servers {
            let ServerKind::Http(http) = &server.kind else {
                continue;
            };
            for account in &http.accounts {
                let owner = owners.entry(*account).or_insert(server.id);
                *owner = server.id.min(*owner);
            }
        }

        owners.extend(servers.iter().map(|server| (server.id, server.id)));
        self.0.send_if_modified(|current| {
            let is_changed = *current != owners;
            *current = owners;
            is_changed
        });
    }

    /// Also `true` for an ID that nobody owns yet.
    pub fn belongs_to(&self, account: McpServerId, router: McpServerId) -> bool {
        let owners = self.0.borrow();
        owners.get(&account).is_none_or(|owner| *owner == router)
    }

    /// Whether the list of servers gives this router any account.
    pub fn has_accounts(&self, router: McpServerId) -> bool {
        let owners = self.0.borrow();
        let is_account =
            |(id, owner): (&McpServerId, &McpServerId)| *owner == router && id != owner;
        owners.iter().any(is_account)
    }

    pub fn subscribe(&self) -> watch::Receiver<OwnedIds> {
        self.0.subscribe()
    }
}

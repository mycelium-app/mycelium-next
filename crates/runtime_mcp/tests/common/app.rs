//! An app's server, as `runtime_server` connects it: it answers MCP on every
//! channel that Runtime opens.

use runtime_protocol::{
    app::ChannelId,
    id::{AppId, McpServerId},
    mcp::{AppServer, FromMcp, McpServer, ServerKind, ToMcp},
    raw::RawJson,
    signed_call::audience_of,
};
use serde_json::{Value, json};

use super::{NETWORK, check_signature, signing_key};

/// `asks` wants a person's approval, `notes` writes a line for the person, and
/// `insists` wants an approval every time.
#[derive(Default)]
pub struct PretendApp {
    pub tools: Vec<Value>,
    /// Why no channel can be opened.
    pub is_away: Option<String>,
    pub open: Vec<(ChannelId, AppId)>,
    /// Whether a person had allowed it, for each call that arrived.
    pub approvals: Vec<bool>,
    /// The parameters of each call.
    pub calls: Vec<Value>,
    /// The app that each call arrived at.
    pub called: Vec<AppId>,
}

pub fn app_server(app: &str, name: &str) -> McpServer {
    let app = AppId::new(app);
    McpServer {
        id: McpServerId::of_app(&app),
        name: name.to_owned(),
        kind: ServerKind::App(AppServer {
            app,
            network: NETWORK.to_owned(),
            key: signing_key(),
        }),
    }
}

pub fn app_tool(name: &str, kind: &str) -> Value {
    json!({
        "name": name,
        "title": format!("Title of {name}"),
        "description": "Made for tests",
        "inputSchema": { "type": "object" },
        "_meta": { "mycelium/kind": kind },
    })
}

impl PretendApp {
    pub fn take_in(&mut self, message: &FromMcp) -> Option<ToMcp> {
        match message {
            FromMcp::OpenApp { channel, app } => {
                if self.is_away.is_some() {
                    return Some(ToMcp::AppClosed {
                        channel: *channel,
                        reason: self.is_away.clone(),
                    });
                }

                self.open.push((*channel, app.clone()));
                None
            }
            FromMcp::CloseApp { channel } => {
                self.open.retain(|(open, _)| open != channel);
                None
            }
            FromMcp::ToApp { channel, message } => {
                let open = self.open.iter().find(|(open, _)| open == channel);
                let app = open?.1.clone();
                let answer = self.answer(&app, &message.read().unwrap())?;
                Some(ToMcp::FromApp {
                    channel: *channel,
                    message: RawJson::of(&answer).unwrap(),
                })
            }
            _ => None,
        }
    }

    fn answer(&mut self, app: &AppId, message: &Value) -> Option<Value> {
        let id = message.get("id")?;
        let result = match message["method"].as_str()? {
            "initialize" => json!({
                "protocolVersion": "2025-11-25",
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": { "name": app, "version": "1" },
            }),
            "tools/list" => json!({ "tools": self.tools }),
            "tools/call" => self.call(app, &message["params"]),
            _ => {
                let error = json!({ "code": -32601, "message": "There is no such method" });
                return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
            }
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    fn call(&mut self, app: &AppId, params: &Value) -> Value {
        let text = |text: &str| json!([{ "type": "text", "text": text }]);
        let Some(checked) = check_signature(params, &audience_of(app)) else {
            return json!({ "content": text("not signed"), "isError": true });
        };
        let approved = checked.origin.approved;
        self.approvals.push(approved);
        self.calls.push(params.clone());
        self.called.push(app.clone());
        match params["name"].as_str().unwrap() {
            "asks" if approved => json!({ "content": text("asks ran") }),
            "asks" | "insists" => json!({
                "content": text("ask first"),
                "isError": true,
                "_meta": { "mycelium/ask_first": true },
            }),
            "notes" => json!({
                "content": text("notes ran"),
                "_meta": { "mycelium/note": format!(" Used 2\nmemories{}", "!".repeat(300)) },
            }),
            "odd" => json!({ "content": text("odd ran"), "_meta": "nonsense" }),
            name => json!({ "content": text(&format!("{name} ran")) }),
        }
    }
}
